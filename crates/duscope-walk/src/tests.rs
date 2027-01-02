//! P1-WALK-01: the walk over in-memory trees; P1-WALK-03: directories split
//! into stat batches; P5-WALK-04: each worker's counters.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, ThreadId};
use std::time::Duration;

use proptest::prelude::*;

use super::*;

/// Directories in the synthetic trees of the acceptance checks.
const DIRS: u32 = 10_000;

/// A tree of `DIRS` directories: directory `i` hangs below one of the
/// `window` directories before it (`picks[i - 1]` chooses which), and holds
/// `files[i]` files. A small window makes a deep tree (a window of 16 nests
/// about 600 levels), a large one a wide tree.
fn synthetic(picks: &[u32], window: u32, files: &[u8]) -> MemProvider {
    let mut tree = MemProvider::new("/mem");
    let mut paths = vec![PathBuf::new()];
    for (i, pick) in (1..DIRS).zip(picks) {
        let back = pick % window.min(i) + 1;
        let path = paths[(i - back) as usize].join(format!("d{i}"));
        tree.dir(&path);
        paths.push(path);
    }
    for (path, &count) in paths.iter().zip(files) {
        for j in 0..count {
            tree.file(path.join(format!("f{j}")), u64::from(j) * 1000);
        }
    }
    tree
}

/// Records every directory read.
struct Counting<'a> {
    inner: &'a MemProvider,
    reads: Mutex<Vec<(DirId, PathBuf)>>,
}

impl Provider for Counting<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.reads.lock().unwrap().push((dir.id(), dir.path()));
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

/// Sets the cancellation flag during its `after`-th read.
struct CancelAfter<'a> {
    inner: &'a MemProvider,
    after: usize,
    reads: AtomicUsize,
    cancel: Arc<AtomicBool>,
}

impl Provider for CancelAfter<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        if self.reads.fetch_add(1, Ordering::Relaxed) + 1 == self.after {
            self.cancel.store(true, Ordering::Relaxed);
        }
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

/// Holds each thread's first pass until `threads` threads have passed, or
/// ten seconds have gone by. A test proves that work reached that many
/// workers without relying on timing, and a worker that never comes fails
/// the test's assertion instead of hanging it.
pub(crate) struct Gate {
    threads: usize,
    seen: Mutex<HashSet<ThreadId>>,
    all: Condvar,
}

impl Gate {
    pub(crate) fn new(threads: usize) -> Gate {
        Gate {
            threads,
            seen: Mutex::new(HashSet::new()),
            all: Condvar::new(),
        }
    }

    pub(crate) fn pass(&self) {
        let mut seen = self.seen.lock().unwrap();
        if seen.insert(thread::current().id()) {
            self.all.notify_all();
            let wait = self
                .all
                .wait_timeout_while(seen, Duration::from_secs(10), |seen| {
                    seen.len() < self.threads
                });
            drop(wait.unwrap());
        }
    }
}

/// Lists the first `keep` children of every directory and leaves the rest
/// for stat batches, recording which threads read the batches. Each
/// worker's first batch waits at `gate`. With `fail_stats`, every batch
/// fails as if its directory had vanished.
struct Splitting<'a> {
    inner: &'a MemProvider,
    keep: usize,
    fail_stats: bool,
    batches: Mutex<Vec<(usize, ThreadId)>>,
    gate: Gate,
}

impl Provider for Splitting<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn read_dir_split(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
    ) -> io::Result<()> {
        let mut all = Vec::new();
        self.inner.read_dir(dir, opts, &mut all, errs)?;
        let rest = all.split_off(all.len().min(self.keep));
        out.extend(all);
        later.extend(rest.into_iter().map(|entry| entry.name));
        Ok(())
    }

    fn stat_names(
        &self,
        dir: &DirHandle,
        names: &[NameRef],
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.batches
            .lock()
            .unwrap()
            .push((names.len(), thread::current().id()));
        self.gate.pass();
        if self.fail_stats {
            return Err(io::Error::from_raw_os_error(2));
        }
        let wanted: HashSet<&NameRef> = names.iter().collect();
        let mut all = Vec::new();
        self.inner.read_dir(dir, opts, &mut all, errs)?;
        out.extend(all.into_iter().filter(|entry| wanted.contains(&entry.name)));
        Ok(())
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

fn walk_events(
    provider: &impl Provider,
    root: &Path,
    opts: &WalkOptions,
) -> (Result<WalkSummary, WalkError>, Vec<ScanEvent>) {
    let mut events = Vec::new();
    let result = walk_with(provider, root, opts, |event| events.push(event));
    (result, events)
}

/// Rebuilds every entry's path from the events, checking the order rules on
/// the way: the root comes first, an entry's parent was announced before it
/// and is not yet closed, ids are never reused, and every directory closes
/// once. Returns the paths and each directory's path by id.
fn replay(root: &Path, events: &[ScanEvent]) -> (Vec<PathBuf>, HashMap<DirId, PathBuf>) {
    let mut dirs: HashMap<DirId, PathBuf> = HashMap::new();
    let mut closed = HashSet::new();
    let mut paths = Vec::new();
    let Some(ScanEvent::Entry(first)) = events.first() else {
        panic!(
            "the first event is not the root's entry: {:?}",
            events.first()
        );
    };
    assert_eq!((first.parent, first.dir), (DirId::ROOT, Some(DirId::ROOT)));
    dirs.insert(DirId::ROOT, root.to_owned());
    paths.push(root.to_owned());
    for event in &events[1..] {
        match event {
            ScanEvent::Entry(entry) => {
                let parent = dirs.get(&entry.parent).unwrap_or_else(|| {
                    panic!(
                        "{:?} arrived before its parent {:?}",
                        entry.name, entry.parent
                    )
                });
                assert!(
                    !closed.contains(&entry.parent),
                    "{:?} arrived after its parent closed",
                    entry.name
                );
                let path = parent.join(entry.name.as_os_str());
                assert_eq!(entry.dir.is_some(), entry.kind == Kind::Dir, "{path:?}");
                if let Some(id) = entry.dir {
                    assert!(dirs.insert(id, path.clone()).is_none(), "{id:?} reused");
                }
                paths.push(path);
            }
            ScanEvent::DirClosed { dir, .. } => {
                assert!(dirs.contains_key(dir), "{dir:?} closed before it was seen");
                assert!(closed.insert(*dir), "{dir:?} closed twice");
            }
            ScanEvent::Skipped { dir, .. } => {
                assert!(dirs.contains_key(dir), "{dir:?} skipped before it was seen");
            }
            ScanEvent::Error(_) | ScanEvent::Vanished { .. } | ScanEvent::Volume(_) => {}
        }
    }
    assert_eq!(closed.len(), dirs.len(), "every directory closes");
    (paths, dirs)
}

/// The id `replay` found for the directory at `path`.
fn id_of(dirs: &HashMap<DirId, PathBuf>, path: &str) -> DirId {
    let found = dirs
        .iter()
        .find(|(_, dir)| dir.as_path() == Path::new(path));
    *found.unwrap_or_else(|| panic!("no directory {path}")).0
}

/// Paths as sorted bytes, for comparing large sets of deep paths cheaply.
fn sorted<'a>(paths: impl Iterator<Item = &'a Path>) -> Vec<&'a [u8]> {
    let mut bytes: Vec<&[u8]> = paths.map(|path| path.as_os_str().as_bytes()).collect();
    bytes.sort_unstable();
    bytes
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    #[test]
    fn p1_walk_01_every_directory_is_visited_exactly_once(
        picks in prop::collection::vec(any::<u32>(), DIRS as usize - 1),
        window in prop_oneof![16u32..64, 64u32..1024, Just(DIRS)],
        files in prop::collection::vec(0u8..4, DIRS as usize),
    ) {
        let tree = synthetic(&picks, window, &files);
        for threads in [1, 4, 32] {
            let counting = Counting { inner: &tree, reads: Mutex::default() };
            let opts = WalkOptions { threads, ..WalkOptions::default() };
            let (result, events) = walk_events(&counting, tree.root_path(), &opts);
            let summary = result.unwrap();

            // Every entry arrives once, in an order the sink can follow, and
            // the directories are numbered 0..DIRS.
            let (paths, dirs) = replay(tree.root_path(), &events);
            prop_assert_eq!(sorted(paths.iter().map(PathBuf::as_path)), sorted(tree.paths()));
            let mut ids: Vec<u32> = dirs.keys().map(|id| id.get()).collect();
            ids.sort_unstable();
            prop_assert!(ids.into_iter().eq(0..DIRS), "ids are dense");

            // Each of those directories was read exactly once, at its own path.
            let reads = counting.reads.into_inner().unwrap();
            let mut times = vec![0; DIRS as usize];
            for (id, path) in &reads {
                times[id.index()] += 1;
                prop_assert_eq!(path, &dirs[id]);
            }
            let wrong = times.iter().position(|&n| n != 1);
            prop_assert!(
                wrong.is_none(),
                "{} workers: directory {:?} read {:?} times", threads, wrong, wrong.map(|id| times[id])
            );

            prop_assert_eq!(summary, WalkSummary {
                entries: tree.entry_count() as u64,
                dirs: u64::from(DIRS),
                unreadable_dirs: 0,
                entry_errors: 0,
                vanished: 0,
                excluded: 0,
                skipped_dirs: 0,
                volumes: 1,
                mounts_excluded: 0,
                clones_unavailable: false,
                threads,
                workers: Vec::new(),
                phases: None,
            });
        }
    }
}

#[test]
fn p1_walk_01_cancellation_stops_within_one_directory_per_worker() {
    let picks: Vec<u32> = (0..DIRS - 1)
        .map(|i| i.wrapping_mul(2_654_435_761))
        .collect();
    let tree = synthetic(&picks, 64, &[1; DIRS as usize]);
    for threads in [1, 4, 32] {
        for after in [1, 40, 2_000] {
            let cancel = Arc::new(AtomicBool::new(false));
            let provider = CancelAfter {
                inner: &tree,
                after,
                reads: AtomicUsize::new(0),
                cancel: Arc::clone(&cancel),
            };
            let opts = WalkOptions {
                threads,
                cancel,
                ..WalkOptions::default()
            };
            let (result, events) = walk_events(&provider, tree.root_path(), &opts);
            assert!(
                matches!(result, Err(WalkError::Cancelled)),
                "{threads} workers, cancelled after {after}: {result:?}"
            );
            // The read that set the flag finishes, and each worker may finish
            // the one directory it had started; none starts another.
            let reads = provider.reads.load(Ordering::Relaxed);
            assert!(
                reads <= after + threads,
                "{threads} workers, cancelled after read {after}: {reads} reads"
            );
            assert!(events.len() < tree.entry_count(), "the walk stopped early");
        }
    }
}

#[test]
fn p1_walk_01_an_unreadable_directory_closes_with_its_errno() {
    let mut tree = MemProvider::new("/mem");
    tree.file("a/inside", 10)
        .file("b/visible", 20)
        .unreadable("a", 13);
    let (result, events) = walk_events(&tree, tree.root_path(), &WalkOptions::default());
    let (paths, dirs) = replay(tree.root_path(), &events);
    assert!(!paths.contains(&PathBuf::from("/mem/a/inside")));
    assert!(paths.contains(&PathBuf::from("/mem/b/visible")));
    let a = id_of(&dirs, "/mem/a");
    assert!(events.contains(&ScanEvent::DirClosed {
        dir: a,
        errno: Some(13)
    }));
    let summary = result.unwrap();
    assert_eq!((summary.unreadable_dirs, summary.entries), (1, 4));
}

#[test]
fn p1_walk_01_entries_that_cannot_be_read_become_scan_errors() {
    let mut tree = MemProvider::new("/mem");
    tree.file("d/ok", 1)
        .file("d/gone", 2)
        .unstatable("d/gone", libc::EIO);
    let (result, events) = walk_events(&tree, tree.root_path(), &WalkOptions::default());
    let (paths, dirs) = replay(tree.root_path(), &events);
    assert!(!paths.contains(&PathBuf::from("/mem/d/gone")));
    assert!(events.contains(&ScanEvent::Error(ScanError {
        dir: id_of(&dirs, "/mem/d"),
        name: NameRef::from("gone"),
        errno: libc::EIO,
    })));
    assert_eq!(result.unwrap().entry_errors, 1);
}

#[test]
fn p1_walk_01_symlinks_are_listed_and_not_entered() {
    let mut tree = MemProvider::new("/mem");
    tree.dir("real").symlink("link", 4);
    let counting = Counting {
        inner: &tree,
        reads: Mutex::default(),
    };
    let (result, events) = walk_events(&counting, tree.root_path(), &WalkOptions::default());
    let link = events.iter().find_map(|event| match event {
        ScanEvent::Entry(entry) if entry.name == NameRef::from("link") => Some(entry),
        _ => None,
    });
    let link = link.expect("the symlink is listed");
    assert_eq!(
        (link.kind, link.dir, link.apparent),
        (Kind::Symlink, None, 4)
    );
    let reads = counting.reads.into_inner().unwrap();
    assert!(reads.iter().all(|(_, path)| path != Path::new("/mem/link")));
    assert_eq!(result.unwrap().dirs, 2);
}

#[test]
fn p1_walk_01_a_file_root_is_the_whole_walk() {
    let mut tree = MemProvider::new("/mem");
    tree.file("only", 5000);
    let root = Path::new("/mem/only");
    let (result, events) = walk_events(&tree, root, &WalkOptions::default());
    let summary = result.unwrap();
    assert_eq!((summary.entries, summary.dirs), (1, 0));
    // The root's volume follows its entry (P1-WALK-06).
    let [ScanEvent::Entry(entry), ScanEvent::Volume(_)] = events.as_slice() else {
        panic!("one entry expected: {events:?}");
    };
    assert_eq!(entry.name, NameRef::from("only"));
    assert_eq!((entry.parent, entry.dir), (DirId::ROOT, None));
    assert_eq!((entry.apparent, entry.allocated), (5000, 8192));
}

#[test]
fn p1_walk_01_an_unreadable_root_is_an_error() {
    let tree = MemProvider::new("/mem");
    let (result, events) = walk_events(&tree, Path::new("/elsewhere"), &WalkOptions::default());
    match result {
        Err(WalkError::Root { path, source }) => {
            assert_eq!(path, Path::new("/elsewhere"));
            assert_eq!(source.kind(), io::ErrorKind::NotFound);
        }
        other => panic!("expected a root error: {other:?}"),
    }
    assert!(events.is_empty());
}

#[test]
fn p1_walk_01_full_attrs_only_when_asked() {
    let mut tree = MemProvider::new("/mem");
    tree.file("a/b", 1).symlink("c", 3);
    for (attrs, full) in [(Attrs::Basic, false), (Attrs::Full, true)] {
        let opts = WalkOptions {
            attrs,
            ..WalkOptions::default()
        };
        let (result, events) = walk_events(&tree, tree.root_path(), &opts);
        result.unwrap();
        for event in &events {
            if let ScanEvent::Entry(entry) = event {
                assert_eq!(entry.full.is_some(), full, "{attrs:?} {:?}", entry.name);
            }
        }
    }
}

#[test]
fn p1_walk_01_threads_default_to_the_providers_choice() {
    let tree = MemProvider::new("/mem");
    let (result, _) = walk_events(&tree, tree.root_path(), &WalkOptions::default());
    let threads = result.unwrap().threads;
    assert_eq!(threads, tree.default_threads());
    assert!((4..=32).contains(&threads), "{threads}");
}

#[test]
fn p1_walk_01_flags_keep_their_bit_values() {
    // The index stores these bits; changing one would misread every index
    // written before.
    let bits = [
        (Flags::SPARSE, 1),
        (Flags::COMPRESSED, 2),
        (Flags::DATALESS, 4),
        (Flags::PURGEABLE, 8),
        (Flags::MAY_SHARE, 16),
        (Flags::SHARES_ALL, 32),
        (Flags::MOUNT_ROOT, 64),
        (Flags::SUBVOLUME, 128),
    ];
    for (flag, bit) in bits {
        assert_eq!(flag.bits(), bit, "{flag:?}");
    }
    assert_eq!(Flags::all().bits(), 0xff);
}

#[test]
fn p1_walk_03_a_wide_directory_is_read_in_batches_by_several_workers() {
    let mut tree = MemProvider::new("/mem");
    for i in 0..20_000 {
        tree.file(format!("wide/f{i}"), 10);
    }
    // Subdirectories that only the stat batches find are still entered.
    for i in 0..3 {
        tree.file(format!("wide/sub{i}/inside"), 1);
    }
    let provider = Splitting {
        inner: &tree,
        keep: 100,
        fail_stats: false,
        batches: Mutex::new(Vec::new()),
        gate: Gate::new(4),
    };
    let opts = WalkOptions {
        threads: 4,
        ..WalkOptions::default()
    };
    let (result, events) = walk_events(&provider, tree.root_path(), &opts);
    let summary = result.unwrap();
    let (paths, _) = replay(tree.root_path(), &events);
    assert_eq!(
        sorted(paths.iter().map(PathBuf::as_path)),
        sorted(tree.paths())
    );
    assert_eq!(summary.entries, tree.entry_count() as u64);

    let batches = provider.batches.lock().unwrap();
    // wide/ leaves 19,903 names: 19 full batches of 1,024 and one of 447.
    assert_eq!(
        batches.len(),
        20,
        "{:?}",
        batches.iter().map(|b| b.0).collect::<Vec<_>>()
    );
    assert!(batches.iter().all(|&(len, _)| len <= STAT_BATCH));
    let threads: HashSet<ThreadId> = batches.iter().map(|&(_, thread)| thread).collect();
    assert_eq!(threads.len(), 4, "every worker read some of the batches");
}

#[test]
fn p1_walk_03_a_failed_stat_batch_records_every_name() {
    let mut tree = MemProvider::new("/mem");
    for i in 0..1_500 {
        tree.file(format!("f{i}"), 10);
    }
    let provider = Splitting {
        inner: &tree,
        keep: 0,
        fail_stats: true,
        batches: Mutex::new(Vec::new()),
        gate: Gate::new(1),
    };
    let opts = WalkOptions {
        threads: 2,
        ..WalkOptions::default()
    };
    let (result, events) = walk_events(&provider, tree.root_path(), &opts);
    let summary = result.unwrap();
    replay(tree.root_path(), &events);
    // Two batches, of 1,024 and 476 names, both failed as if the directory
    // had vanished: only the root was read, and every name of both batches
    // is recorded as vanished.
    let batches = provider.batches.lock().unwrap();
    let mut sizes: Vec<usize> = batches.iter().map(|&(len, _)| len).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [476, 1_024]);
    assert_eq!(summary.entries, 1);
    assert_eq!(summary.vanished, 1_500);
    assert_eq!(summary.entry_errors, 0);
    let named: HashSet<Vec<u8>> = events
        .iter()
        .filter_map(|e| match e {
            ScanEvent::Vanished {
                name: Some(name), ..
            } => Some(name.as_bytes().to_vec()),
            _ => None,
        })
        .collect();
    assert_eq!(named.len(), 1_500);
    assert!((0..1_500).all(|i| named.contains(format!("f{i}").as_bytes())));
}

#[test]
fn p1_walk_03_stat_batches_hold_only_their_own_names() {
    let count: usize = 200_000;
    let later: Vec<NameRef> = (0..count)
        .map(|i| NameRef::from(format!("f{i}").as_str()))
        .collect();
    let batches: Vec<Vec<NameRef>> = stat_batches(later).collect();
    assert_eq!(batches.len(), count.div_ceil(STAT_BATCH));
    assert!(
        batches
            .iter()
            .all(|b| !b.is_empty() && b.capacity() <= STAT_BATCH)
    );
    assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), count);
    // The job Vecs together hold room for the names they carry, not the
    // tail of the listing each time: under 64 bytes per name.
    let held: usize = batches.iter().map(Vec::capacity).sum::<usize>() * size_of::<NameRef>();
    assert!(held <= 64 * count, "{held} bytes held for {count} names");
}

/// Skips every directory named `skipped`.
struct Skipping<'a> {
    inner: &'a MemProvider,
}

impl Provider for Skipping<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        assert!(
            !dir.path().ends_with("skipped"),
            "a skipped directory was read"
        );
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn skip(&self, _dir: &DirHandle, entry: &Entry, _opts: &WalkOptions) -> Option<Skip> {
        (entry.name.as_bytes() == b"skipped").then_some(Skip::Firmlinked)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

#[test]
fn p1_walk_07_a_skipped_directory_is_listed_not_entered() {
    let mut tree = MemProvider::new("/mem");
    tree.file("a/skipped/inside", 10).file("a/kept/inside", 10);
    let provider = Skipping { inner: &tree };
    let (result, events) = walk_events(&provider, tree.root_path(), &WalkOptions::default());
    let summary = result.unwrap();
    let (paths, dirs) = replay(tree.root_path(), &events);
    assert!(paths.contains(&PathBuf::from("/mem/a/skipped")));
    assert!(!paths.contains(&PathBuf::from("/mem/a/skipped/inside")));
    assert!(paths.contains(&PathBuf::from("/mem/a/kept/inside")));
    assert_eq!(summary.skipped_dirs, 1);
    // Skipped, then closed with no error, right after its parent's entries.
    let skipped = id_of(&dirs, "/mem/a/skipped");
    let at = events
        .iter()
        .position(|e| {
            *e == ScanEvent::Skipped {
                dir: skipped,
                reason: Skip::Firmlinked,
                automount: false,
            }
        })
        .unwrap();
    assert_eq!(
        events[at + 1],
        ScanEvent::DirClosed {
            dir: skipped,
            errno: None
        }
    );
    assert_eq!(Skip::Firmlinked.as_str(), "firmlinked");
}

/// A mount in [`Mounted`]'s table: its path, mount id and class.
struct MountRow {
    path: &'static str,
    mnt_id: u64,
    class: VolumeClass,
}

/// A mount table row.
fn row(path: &'static str, mnt_id: u64, class: VolumeClass) -> MountRow {
    MountRow {
        path,
        mnt_id,
        class,
    }
}

/// A [`MemProvider`] with mounts: each entry takes the mount id of the
/// longest mount path above it, a mount point carries `Boundary::Mount` and
/// `MOUNT_ROOT`, and `bind_of` gives a mount point the identity of another
/// directory, as a bind mount does.
struct Mounted<'a> {
    inner: &'a MemProvider,
    mounts: Vec<MountRow>,
    /// Automount points not yet triggered, as Linux reads them: a
    /// `Boundary::Mount` without `MOUNT_ROOT`, in the mount around them.
    automounts: Vec<&'static str>,
    bind_of: Option<(&'static str, &'static str)>,
    /// Paths that are firmlinks, and the one mount point the provider skips
    /// as reached through them.
    firmlinks: Vec<&'static str>,
    firmlinked: Option<&'static str>,
    /// The mount `-x` keeps the walk on beside the root's, and the roots
    /// it was asked for.
    joined: Option<u64>,
    joined_calls: Mutex<Vec<PathBuf>>,
    /// Paths `volume` and `mount_info` were asked about.
    volume_calls: Mutex<Vec<PathBuf>>,
    mount_info_calls: Mutex<Vec<PathBuf>>,
    /// Directories read: entering an automount point would mount it.
    reads: Mutex<Vec<PathBuf>>,
    /// A mount whose volume `volume` reads only once the walk has read the
    /// directory there, or ten seconds have gone by.
    held_until_read: Option<&'static str>,
    /// Told of each read.
    read: Condvar,
    /// Whether a `volume` so held saw the read it waited for.
    overtaken: AtomicBool,
}

impl<'a> Mounted<'a> {
    fn new(inner: &'a MemProvider, mounts: Vec<MountRow>) -> Mounted<'a> {
        Mounted {
            inner,
            mounts,
            automounts: Vec::new(),
            bind_of: None,
            firmlinks: Vec::new(),
            firmlinked: None,
            joined: None,
            joined_calls: Mutex::new(Vec::new()),
            volume_calls: Mutex::new(Vec::new()),
            mount_info_calls: Mutex::new(Vec::new()),
            reads: Mutex::new(Vec::new()),
            held_until_read: None,
            read: Condvar::new(),
            overtaken: AtomicBool::new(false),
        }
    }
}

impl Mounted<'_> {
    /// Waits for the read of `path`, if `held_until_read` names it.
    fn hold(&self, path: &Path) {
        if self.held_until_read.is_none_or(|at| path != Path::new(at)) {
            return;
        }
        let reads = self.reads.lock().unwrap();
        let unread = |reads: &mut Vec<PathBuf>| !reads.iter().any(|read| read == path);
        let wait = self
            .read
            .wait_timeout_while(reads, Duration::from_secs(10), unread);
        let timed_out = wait.unwrap().1.timed_out();
        self.overtaken.store(!timed_out, Ordering::Relaxed);
    }

    fn mount_of(&self, path: &Path) -> Option<&MountRow> {
        self.mounts
            .iter()
            .filter(|m| path.starts_with(m.path))
            .max_by_key(|m| m.path.len())
    }

    fn fix(&self, path: &Path, entry: &mut Entry) {
        if let Some(mount) = self.mount_of(path) {
            entry.mnt_id = mount.mnt_id;
            if path == Path::new(mount.path) {
                entry.boundary = Boundary::Mount;
                entry.flags.insert(Flags::MOUNT_ROOT);
            }
        }
        if self.automounts.iter().any(|a| path == Path::new(a)) {
            entry.boundary = Boundary::Mount;
        }
        if self.firmlinks.iter().any(|f| path == Path::new(f)) {
            entry.boundary = Boundary::Firmlink;
        }
        if let Some((point, target)) = self.bind_of
            && path == Path::new(point)
        {
            let target = self
                .inner
                .root(Path::new(target), &WalkOptions::default())
                .unwrap();
            (entry.dev, entry.ino) = (target.dev, target.ino);
        }
    }
}

impl Provider for Mounted<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.reads.lock().unwrap().push(dir.path());
        self.read.notify_all();
        let start = out.len();
        self.inner.read_dir(dir, opts, out, errs)?;
        for entry in &mut out[start..] {
            self.fix(&dir.path().join(entry.name.as_os_str()), entry);
        }
        Ok(())
    }

    fn follow(&self, path: &Path, opts: &WalkOptions) -> io::Result<(PathBuf, Entry)> {
        let (real, mut entry) = self.inner.follow(path, opts)?;
        self.fix(&real, &mut entry);
        Ok((real, entry))
    }

    fn untriggered_automount(&self, entry: &Entry) -> bool {
        entry.boundary == Boundary::Mount && !entry.flags.contains(Flags::MOUNT_ROOT)
    }

    fn skip(&self, _dir: &DirHandle, entry: &Entry, _opts: &WalkOptions) -> Option<Skip> {
        let firmlinked = self.firmlinked?;
        (entry.boundary == Boundary::Mount
            && self
                .mount_of(Path::new(firmlinked))
                .is_some_and(|m| m.mnt_id == entry.mnt_id))
        .then_some(Skip::Firmlinked)
    }

    fn joined_volume(&self, root: &Path) -> Option<u64> {
        self.joined_calls.lock().unwrap().push(root.to_owned());
        self.joined
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.volume_calls.lock().unwrap().push(path.to_owned());
        self.hold(path);
        let mut volume = self.inner.volume(path)?;
        if let Some(mount) = self.mount_of(path) {
            volume.mount_point = PathBuf::from(mount.path);
            volume.mnt_id = mount.mnt_id;
            volume.class = mount.class;
        }
        Ok(volume)
    }

    fn mount_info(&self, path: &Path, _dev: u64) -> io::Result<VolumeInfo> {
        self.mount_info_calls.lock().unwrap().push(path.to_owned());
        let mut volume = self.inner.volume(path)?;
        if let Some(mount) = self.mount_of(path) {
            volume.mount_point = PathBuf::from(mount.path);
            volume.class = mount.class;
            (volume.total_bytes, volume.free_bytes) = (0, 0);
        }
        Ok(volume)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        let mut entry = self.inner.root(path, opts)?;
        self.fix(path, &mut entry);
        Ok(entry)
    }
}

/// What a walk of the mount tree read and reported.
struct MountWalk {
    paths: Vec<PathBuf>,
    volumes: Vec<VolumeInfo>,
    skips: Vec<(PathBuf, Skip)>,
    summary: WalkSummary,
}

/// A tree with a mount of each kind under /mem, walked with `opts`.
fn walk_mounts(opts: &WalkOptions) -> MountWalk {
    let mut tree = MemProvider::new("/mem");
    tree.file("disk/a", 1)
        .file("tmp/b", 1)
        .file("proc/c", 1)
        .file("nfs/d", 1)
        .file("plain/e", 1)
        .dir("disk/loop");
    let mut provider = Mounted::new(
        &tree,
        vec![
            row("/mem", 1, VolumeClass::Local),
            row("/mem/disk", 2, VolumeClass::Local),
            row("/mem/tmp", 3, VolumeClass::Memory),
            row("/mem/proc", 4, VolumeClass::Kernel),
            row("/mem/nfs", 5, VolumeClass::Network),
            row("/mem/disk/loop", 6, VolumeClass::Local),
        ],
    );
    // /mem bind-mounted on /mem/disk/loop: entering it would loop.
    provider.bind_of = Some(("/mem/disk/loop", "/mem"));
    let (result, events) = walk_events(&provider, tree.root_path(), opts);
    let summary = result.unwrap();
    let (paths, dirs) = replay(tree.root_path(), &events);
    let mut volumes = Vec::new();
    let mut skips = Vec::new();
    for event in events {
        match event {
            ScanEvent::Volume(volume) => volumes.push(volume),
            ScanEvent::Skipped { dir, reason, .. } => skips.push((dirs[&dir].clone(), reason)),
            _ => {}
        }
    }
    skips.sort_by(|a, b| a.0.cmp(&b.0));
    MountWalk {
        paths,
        volumes,
        skips,
        summary,
    }
}

#[test]
fn p1_walk_06_mounts_are_crossed_by_default() {
    let MountWalk {
        paths,
        volumes,
        skips,
        summary,
    } = walk_mounts(&WalkOptions::default());
    assert!(paths.contains(&PathBuf::from("/mem/disk/a")));
    assert!(paths.contains(&PathBuf::from("/mem/tmp/b")));
    assert!(
        !paths.contains(&PathBuf::from("/mem/proc/c")),
        "kernel mounts are never entered"
    );
    assert!(
        !paths.contains(&PathBuf::from("/mem/nfs/d")),
        "nor network mounts by default"
    );
    assert_eq!(
        skips,
        [
            (PathBuf::from("/mem/disk/loop"), Skip::BindCycle),
            (PathBuf::from("/mem/nfs"), Skip::Network),
            (PathBuf::from("/mem/proc"), Skip::Kernel),
        ]
    );
    // The root's volume, then one per mount met.
    let ids: Vec<(u64, bool, Option<Skip>)> = volumes
        .iter()
        .map(|v| (v.mnt_id, v.entered(), v.reason))
        .collect();
    assert_eq!(ids[0], (1, true, None));
    let mut rest = ids[1..].to_vec();
    rest.sort_by_key(|v| v.0);
    assert_eq!(
        rest,
        [
            (2, true, None),
            (3, true, None),
            (4, false, Some(Skip::Kernel)),
            (5, false, Some(Skip::Network)),
            (6, false, Some(Skip::BindCycle)),
        ]
    );
    assert_eq!((summary.volumes, summary.mounts_excluded), (6, 3));
    assert_eq!(
        volumes.iter().find(|v| v.mnt_id == 3).unwrap().class,
        VolumeClass::Memory
    );
}

#[test]
fn p1_walk_06_include_network_enters_network_mounts() {
    let opts = WalkOptions {
        include_network: true,
        ..WalkOptions::default()
    };
    let MountWalk {
        paths,
        skips,
        summary,
        ..
    } = walk_mounts(&opts);
    assert!(paths.contains(&PathBuf::from("/mem/nfs/d")));
    assert!(!skips.iter().any(|(_, reason)| *reason == Skip::Network));
    assert!(
        skips.contains(&(PathBuf::from("/mem/proc"), Skip::Kernel)),
        "kernel mounts still not"
    );
    assert_eq!(
        summary.mounts_excluded, 2,
        "the kernel mount and the bind cycle"
    );
}

#[test]
fn p1_walk_06_one_file_system_stays_on_the_root_mount() {
    let opts = WalkOptions {
        one_file_system: true,
        ..WalkOptions::default()
    };
    let MountWalk {
        paths,
        skips,
        summary,
        ..
    } = walk_mounts(&opts);
    assert!(paths.contains(&PathBuf::from("/mem/plain/e")));
    for other in ["/mem/disk/a", "/mem/tmp/b"] {
        assert!(!paths.contains(&PathBuf::from(other)), "{other}");
    }
    assert!(skips.contains(&(PathBuf::from("/mem/disk"), Skip::OneFileSystem)));
    assert!(skips.contains(&(PathBuf::from("/mem/tmp"), Skip::OneFileSystem)));
    assert_eq!(summary.mounts_excluded, 4);
}

#[test]
fn p5_walk_17_x_enters_the_mount_the_provider_joins_to_the_root_and_no_other() {
    // macOS's / in small: the root's volume (1), the Data volume (2) at
    // /mem/sys/data, which the provider joins to the root, and another
    // volume (3) beside it.
    let mut tree = MemProvider::new("/mem");
    tree.file("bin/ls", 1)
        .file("sys/data/sw/b", 1)
        .file("sys/data/disk/c", 1)
        .file("other/d", 1);
    let mut provider = Mounted::new(
        &tree,
        vec![
            row("/mem", 1, VolumeClass::Local),
            row("/mem/sys/data", 2, VolumeClass::Local),
            row("/mem/sys/data/disk", 3, VolumeClass::Local),
            row("/mem/other", 3, VolumeClass::Local),
        ],
    );
    provider.joined = Some(2);
    let x = WalkOptions {
        one_file_system: true,
        ..WalkOptions::default()
    };
    let (result, events) = walk_events(&provider, tree.root_path(), &x);
    let summary = result.unwrap();
    let (paths, dirs) = replay(tree.root_path(), &events);
    assert!(paths.contains(&PathBuf::from("/mem/sys/data/sw/b")));
    for other in ["/mem/sys/data/disk/c", "/mem/other/d"] {
        assert!(!paths.contains(&PathBuf::from(other)), "{other}");
    }
    let skipped: Vec<(PathBuf, Skip)> = events
        .iter()
        .filter_map(|e| match e {
            ScanEvent::Skipped { dir, reason, .. } => Some((dirs[dir].clone(), *reason)),
            _ => None,
        })
        .collect();
    assert!(skipped.contains(&(PathBuf::from("/mem/sys/data/disk"), Skip::OneFileSystem)));
    assert!(skipped.contains(&(PathBuf::from("/mem/other"), Skip::OneFileSystem)));
    assert!(
        !skipped
            .iter()
            .any(|(path, _)| path == Path::new("/mem/sys/data"))
    );
    // The joined volume is reported once, entered; volume 3 not entered,
    // whichever of its two mount points the workers met first.
    let mut entered: Vec<(u64, bool)> = events
        .iter()
        .filter_map(|e| match e {
            ScanEvent::Volume(v) => Some((v.mnt_id, v.entered())),
            _ => None,
        })
        .collect();
    entered.sort_unstable();
    assert_eq!(entered, [(1, true), (2, true), (3, false)]);
    assert_eq!(summary.mounts_excluded, 1);
    // Asked once, of the root as given; without -x, never asked.
    assert_eq!(*provider.joined_calls.lock().unwrap(), [tree.root_path()]);
    provider.joined_calls.lock().unwrap().clear();
    let (result, _) = walk_events(&provider, tree.root_path(), &WalkOptions::default());
    result.unwrap();
    assert!(provider.joined_calls.lock().unwrap().is_empty());
}

#[test]
fn p1_walk_06_skipped_mounts_are_never_asked_for_sizes() {
    let mut tree = MemProvider::new("/mem");
    tree.file("nfs/d", 1).file("proc/c", 1).file("disk/a", 1);
    let provider = Mounted::new(
        &tree,
        vec![
            row("/mem", 1, VolumeClass::Local),
            row("/mem/nfs", 5, VolumeClass::Network),
            row("/mem/proc", 4, VolumeClass::Kernel),
            row("/mem/disk", 2, VolumeClass::Local),
        ],
    );
    let (result, events) = walk_events(&provider, tree.root_path(), &WalkOptions::default());
    result.unwrap();
    // The root's and the entered disk's volumes are read in full; the
    // network and kernel mounts only from the mount table.
    let mut sized = provider.volume_calls.lock().unwrap().clone();
    sized.sort();
    assert_eq!(sized, [PathBuf::from("/mem"), PathBuf::from("/mem/disk")]);
    let info = provider.mount_info_calls.lock().unwrap().len();
    assert_eq!(
        info, 3,
        "each crossing classified once; a skipped volume's row reuses it"
    );
    let excluded: Vec<u64> = events
        .iter()
        .filter_map(|e| match e {
            ScanEvent::Volume(v) if !v.entered() => Some(v.total_bytes),
            _ => None,
        })
        .collect();
    assert_eq!(excluded, [0, 0], "skipped volumes carry no sizes");
}

#[test]
fn p1_walk_06_a_same_device_bind_mount_is_still_a_cycle() {
    // A kernel before 5.8, or the fallback provider, reports a bind mount on
    // the same device with its parent's mount id and no mount boundary.
    let mut tree = MemProvider::new("/mem");
    tree.file("data/f", 1).dir("data/sub/loop");
    let mut provider = Mounted::new(&tree, vec![row("/mem", 1, VolumeClass::Local)]);
    provider.bind_of = Some(("/mem/data/sub/loop", "/mem/data"));
    let (result, events) = walk_events(&provider, tree.root_path(), &WalkOptions::default());
    let summary = result.unwrap();
    let (paths, dirs) = replay(tree.root_path(), &events);
    assert!(paths.contains(&PathBuf::from("/mem/data/sub/loop")));
    let skipped = id_of(&dirs, "/mem/data/sub/loop");
    assert!(events.contains(&ScanEvent::Skipped {
        dir: skipped,
        reason: Skip::BindCycle,
        automount: false,
    }));
    assert_eq!(
        summary.mounts_excluded, 0,
        "no mount was detected, so no volume row"
    );
}

#[test]
fn p1_walk_06_firmlinks_are_no_crossing_for_one_file_system() {
    // macOS: / on the System volume (1); /users a firmlink onto the Data
    // volume (2), also mounted at /sys/data, which the provider skips as
    // reached through the firmlinks.
    let mut tree = MemProvider::new("/mem");
    tree.file("users/me/notes", 1)
        .file("sys/data/users/me/notes", 1)
        .file("bin/ls", 1);
    let mut provider = Mounted::new(
        &tree,
        vec![
            row("/mem", 1, VolumeClass::Local),
            row("/mem/users", 2, VolumeClass::Local),
            row("/mem/sys/data", 2, VolumeClass::Local),
        ],
    );
    provider.firmlinks = vec!["/mem/users"];
    provider.firmlinked = Some("/mem/sys/data");
    for one_file_system in [false, true] {
        let opts = WalkOptions {
            one_file_system,
            ..WalkOptions::default()
        };
        let (result, events) = walk_events(&provider, tree.root_path(), &opts);
        let summary = result.unwrap();
        let (paths, _) = replay(tree.root_path(), &events);
        assert!(
            paths.contains(&PathBuf::from("/mem/users/me/notes")),
            "-x {one_file_system}"
        );
        assert!(!paths.contains(&PathBuf::from("/mem/sys/data/users/me/notes")));
        // The Data volume is reported once, entered, whichever of its two
        // paths the workers reached first.
        let data: Vec<bool> = events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Volume(v) if v.mnt_id == 2 => Some(v.entered()),
                _ => None,
            })
            .collect();
        assert_eq!(data, [true], "-x {one_file_system}");
        assert_eq!(summary.mounts_excluded, 0);
    }
}

#[test]
fn p5_walk_06_an_untriggered_automount_is_entered_only_under_include_network() {
    // /mem/auto lies in the root's mount and /mem/disk/auto in an entered
    // local one, each read as Linux reads an automount point not yet
    // triggered: a mount boundary, no mount root, its parent's mount id.
    let mut tree = MemProvider::new("/mem");
    tree.file("plain/e", 1)
        .file("auto/inside", 1)
        .file("disk/a", 1)
        .file("disk/auto/inside", 1);
    let mut provider = Mounted::new(
        &tree,
        vec![
            row("/mem", 1, VolumeClass::Local),
            row("/mem/disk", 2, VolumeClass::Local),
        ],
    );
    provider.automounts = vec!["/mem/auto", "/mem/disk/auto"];
    let (auto, disk, inner) = (
        PathBuf::from("/mem/auto"),
        PathBuf::from("/mem/disk"),
        PathBuf::from("/mem/disk/auto"),
    );
    for (one_file_system, include_network, skips) in [
        (
            false,
            false,
            vec![(&auto, Skip::Network), (&inner, Skip::Network)],
        ),
        (false, true, vec![]),
        (
            true,
            false,
            vec![(&auto, Skip::OneFileSystem), (&disk, Skip::OneFileSystem)],
        ),
        (
            true,
            true,
            vec![(&auto, Skip::OneFileSystem), (&disk, Skip::OneFileSystem)],
        ),
    ] {
        let flags = format!("-x {one_file_system}, --include-network {include_network}");
        let opts = WalkOptions {
            one_file_system,
            include_network,
            ..WalkOptions::default()
        };
        provider.reads.lock().unwrap().clear();
        provider.mount_info_calls.lock().unwrap().clear();
        let (result, events) = walk_events(&provider, tree.root_path(), &opts);
        let summary = result.unwrap();
        let (paths, dirs) = replay(tree.root_path(), &events);
        let mut skipped: Vec<(PathBuf, Skip)> = events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Skipped { dir, reason, .. } => Some((dirs[dir].clone(), *reason)),
                _ => None,
            })
            .collect();
        skipped.sort_by(|a, b| a.0.cmp(&b.0));
        let skips: Vec<(PathBuf, Skip)> = skips.into_iter().map(|(p, s)| (p.clone(), s)).collect();
        assert_eq!(skipped, skips, "{flags}");
        assert!(paths.contains(&auto), "{flags}: listed either way");
        // A point not entered is never read: reading it would mount it.
        let reads = provider.reads.lock().unwrap().clone();
        for point in [&auto, &inner] {
            let entered = !skipped.iter().any(|(p, _)| point.starts_with(p));
            assert_eq!(reads.contains(point), entered, "{flags}: {point:?}");
            assert_eq!(paths.contains(&point.join("inside")), entered, "{flags}");
        }
        // Neither is classified or reported as a volume: the mount it
        // carries is its parent's, reported already.
        let info = provider.mount_info_calls.lock().unwrap().clone();
        assert_eq!(info, std::slice::from_ref(&disk), "{flags}");
        let volumes: Vec<(u64, bool)> = events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Volume(v) => Some((v.mnt_id, v.entered())),
                _ => None,
            })
            .collect();
        assert_eq!(volumes, [(1, true), (2, !one_file_system)], "{flags}");
        assert_eq!(
            summary.mounts_excluded,
            u64::from(one_file_system),
            "{flags}: only the disk under -x"
        );
    }
}

#[test]
fn p5_walk_06_a_skipped_automount_point_is_marked_on_its_event() {
    // /mem/auto in the root's mount and /mem/disk/auto in a local one are
    // automount points not yet triggered, and so is /mem/skip, which an
    // exclude matches; /mem/net is a network mount.
    let mut tree = MemProvider::new("/mem");
    tree.file("auto/inside", 1)
        .file("net/a", 1)
        .file("disk/auto/inside", 1)
        .file("skip/inside", 1);
    let mut provider = Mounted::new(
        &tree,
        vec![
            row("/mem", 1, VolumeClass::Local),
            row("/mem/net", 2, VolumeClass::Network),
            row("/mem/disk", 3, VolumeClass::Local),
        ],
    );
    provider.automounts = vec!["/mem/auto", "/mem/disk/auto", "/mem/skip"];
    let skip = globset::Glob::new("**/skip").unwrap();
    let excludes = crate::glob::Set::new([&skip], crate::glob::Limits::Shell).unwrap();
    let (auto, inner) = (PathBuf::from("/mem/auto"), PathBuf::from("/mem/disk/auto"));
    // The volumes not entered: the network mount, and under -x the disk.
    for (one_file_system, include_network, marked, volumes) in [
        (false, false, vec![&auto, &inner], 1),
        // Under -x the walk does not reach the inner one.
        (true, false, vec![&auto], 2),
        (true, true, vec![&auto], 2),
        (false, true, vec![], 0),
    ] {
        let flags = format!("-x {one_file_system}, --include-network {include_network}");
        let opts = WalkOptions {
            one_file_system,
            include_network,
            excludes: excludes.clone(),
            ..WalkOptions::default()
        };
        let (result, events) = walk_events(&provider, tree.root_path(), &opts);
        let summary = result.unwrap();
        let (_, dirs) = replay(tree.root_path(), &events);
        let mut skipped: Vec<(PathBuf, bool)> = events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Skipped { dir, automount, .. } => Some((dirs[dir].clone(), *automount)),
                _ => None,
            })
            .collect();
        skipped.sort();
        // A point not entered for a mount's reason is marked; the network
        // mount, -x's disk and the excluded point are not, whatever they are.
        let found: Vec<&PathBuf> = skipped.iter().filter(|s| s.1).map(|s| &s.0).collect();
        assert_eq!(found, marked, "{flags}: {skipped:?}");
        assert!(
            skipped.contains(&(PathBuf::from("/mem/skip"), false)),
            "{flags}: {skipped:?}"
        );
        // The walk's own count is the volumes', as before.
        assert_eq!(summary.mounts_excluded, volumes, "{flags}");
    }
}

#[test]
fn p1_walk_06_a_handle_walks_back_to_the_root() {
    let root = Arc::new(DirHandle::detached("/r", 0));
    let mut entry = MemProvider::new("/r")
        .root(Path::new("/r"), &WalkOptions::default())
        .unwrap();
    entry.name = NameRef::from("a");
    let child = DirHandle::new(DirId::new(1), None, &entry, Some(Arc::clone(&root)), None);
    let paths: Vec<PathBuf> = child.ancestors().map(DirHandle::path).collect();
    assert_eq!(paths, [Path::new("/r/a"), Path::new("/r")]);
    assert_eq!(
        (child.depth(), child.parent().map(DirHandle::depth)),
        (1, Some(0))
    );
}

/// The relative path of the directory `levels` down a chain of `d`s.
fn chain(levels: usize) -> PathBuf {
    std::iter::repeat_n("d", levels).collect()
}

/// The depths around the 64th level, where the cycle test of a directory
/// turns from comparing each directory above it to looking the deeper
/// ones up, that a test of a directory `levels` down binds or links to:
/// the root, each side of that level, and each side of `levels`.
fn depths_above(levels: usize) -> Vec<usize> {
    let mut depths: Vec<usize> = [0, 1, 62, 63, 64, 65]
        .into_iter()
        .chain([65, 64, 63, 2, 1].map(|up| levels.saturating_sub(up)))
        .filter(|&depth| depth < levels)
        .collect();
    depths.sort_unstable();
    depths.dedup();
    depths
}

/// A [`MemProvider`] in which each directory of `binds` has the identity
/// of another, as a bind mount gives its mount point its source's, and the
/// mount id around it, as a kernel before 5.8 or the fallback provider
/// reports a bind mount on the same device: no crossing tells it.
struct Bound<'a> {
    inner: &'a MemProvider,
    /// Mount points and their sources, by path.
    binds: Vec<(PathBuf, PathBuf)>,
}

impl Provider for Bound<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let start = out.len();
        self.inner.read_dir(dir, opts, out, errs)?;
        let path = dir.path();
        for entry in &mut out[start..] {
            let at = path.join(entry.name.as_os_str());
            if let Some((_, source)) = self.binds.iter().find(|(point, _)| *point == at) {
                let source = self.inner.root(source, opts)?;
                (entry.dev, entry.ino) = (source.dev, source.ino);
            }
        }
        Ok(())
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

/// P5-WALK-16: a directory bound onto a directory below it is never
/// entered, wherever the two lie: at each depth around the 64th level,
/// where the walk's test of a directory turns from comparing it with each
/// directory above to looking the deeper ones up, and each side of the
/// mount point, with no mount to tell the bind.
#[test]
fn p5_walk_16_a_bind_cycle_is_stopped_at_any_depth() {
    for point in [1, 2, 62, 63, 64, 65, 66, 100, 129, 130] {
        for source in depths_above(point) {
            let mut tree = MemProvider::new("/t");
            tree.file(chain(point).join("f"), 1);
            let root = tree.root_path().to_owned();
            let at = root.join(chain(point));
            let provider = Bound {
                inner: &tree,
                binds: vec![(at.clone(), root.join(chain(source)))],
            };
            let (result, events) = walk_events(&provider, &root, &WalkOptions::default());
            let summary = result.unwrap();
            let (paths, dirs) = replay(&root, &events);
            let case = format!("level {source} bound {point} levels down");
            let skipped: Vec<(&Path, Skip)> = events
                .iter()
                .filter_map(|event| match event {
                    ScanEvent::Skipped { dir, reason, .. } => Some((dirs[dir].as_path(), *reason)),
                    _ => None,
                })
                .collect();
            assert_eq!(skipped, [(at.as_path(), Skip::BindCycle)], "{case}");
            assert!(!paths.contains(&at.join("f")), "{case}: entered");
            assert_eq!(summary.dirs, u64::try_from(point).unwrap() + 1, "{case}");
        }
    }
}

/// P5-WALK-16: under `--follow-symlinks`, a link to a directory above it
/// loops wherever the two lie, at each depth around the 64th level.
#[test]
fn p5_walk_16_a_link_to_a_directory_above_it_loops_at_any_depth() {
    let opts = WalkOptions {
        follow_symlinks: true,
        ..WalkOptions::default()
    };
    for link in [1, 2, 63, 64, 65, 66, 100, 130] {
        for target in depths_above(link) {
            let mut tree = MemProvider::new("/t");
            let root = tree.root_path().to_owned();
            let up = chain(link - 1).join("up");
            tree.link(&up, root.join(chain(target)));
            let (result, events) = walk_events(&tree, &root, &opts);
            result.unwrap();
            let (paths, _) = replay(&root, &events);
            let case = format!("a link {link} levels down to level {target}");
            let errors: Vec<(&[u8], i32)> = events
                .iter()
                .filter_map(|event| match event {
                    ScanEvent::Error(error) => Some((error.name.as_bytes(), error.errno)),
                    _ => None,
                })
                .collect();
            assert_eq!(errors, [(&b"up"[..], libc::ELOOP)], "{case}");
            assert!(!paths.contains(&root.join(&up)), "{case}: followed");
        }
    }
}

/// P5-WALK-16: a deep directory with the identity of another the walk
/// holds, which is not above it, is entered: two siblings 100 levels down,
/// the second bound onto the first, and a directory 70 levels down one
/// branch bound onto one 70 levels down another.
#[test]
fn p5_walk_16_a_deep_directory_held_twice_is_entered_where_it_is_not_above() {
    let mut tree = MemProvider::new("/t");
    let root = tree.root_path().to_owned();
    let bottom = chain(100);
    let (a, b) = (
        Path::new("a").join(chain(70)),
        Path::new("b").join(chain(70)),
    );
    tree.file(bottom.join("x/f"), 1)
        .file(bottom.join("y/f"), 1)
        .file(a.join("f"), 1)
        .file(b.join("f"), 1);
    let provider = Bound {
        inner: &tree,
        binds: vec![
            (root.join(&bottom).join("y"), root.join(&bottom).join("x")),
            (root.join(&b), root.join(&a)),
        ],
    };
    for threads in [1, 4] {
        let opts = WalkOptions {
            threads,
            ..WalkOptions::default()
        };
        let (result, events) = walk_events(&provider, &root, &opts);
        let summary = result.unwrap();
        let (paths, _) = replay(&root, &events);
        for file in [
            bottom.join("x/f"),
            bottom.join("y/f"),
            a.join("f"),
            b.join("f"),
        ] {
            assert!(
                paths.contains(&root.join(&file)),
                "{file:?} ({threads} threads)"
            );
        }
        assert_eq!(summary.skipped_dirs, 0, "{threads} threads");
    }
}

/// Records, for each directory read, how many directories its cycle test
/// compares with a directory on no path, and whether it finds the root,
/// its parent and itself on its path.
struct Compared<'a> {
    inner: &'a MemProvider,
    root: DevIno,
    /// By depth.
    seen: Mutex<HashMap<u32, (usize, [bool; 3])>>,
}

impl Provider for Compared<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let mut nowhere = 0;
        assert!(!dir.search((u64::MAX, u64::MAX), &mut nowhere));
        let parent = dir.parent().map_or(self.root, |p| (p.dev(), p.ino()));
        let found =
            [self.root, parent, (dir.dev(), dir.ino())].map(|(dev, ino)| dir.on_path(dev, ino));
        self.seen
            .lock()
            .unwrap()
            .insert(dir.depth(), (nowhere, found));
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

/// P5-WALK-16: the cycle test of a directory compares at most 64
/// directories one by one however deep it lies, where it compared every
/// directory above it, so that a chain's walk grew with the square of its
/// depth: down a chain 3,000 deep, each directory's test of a directory on
/// no path compares itself and each directory above it down to the 63rd
/// level, and those 64 below it, and still finds the root, its parent and
/// itself on its path.
#[test]
fn p5_walk_16_the_cycle_test_compares_at_most_64_directories_at_any_depth() {
    const LEVELS: u32 = 3_000;
    let mut tree = MemProvider::new("/mem");
    tree.dir(chain(LEVELS as usize));
    let root = tree
        .root(tree.root_path(), &WalkOptions::default())
        .unwrap();
    let provider = Compared {
        inner: &tree,
        root: (root.dev, root.ino),
        seen: Mutex::default(),
    };
    let summary = walk_with(&provider, tree.root_path(), &WalkOptions::default(), |_| {}).unwrap();
    assert_eq!(summary.dirs, u64::from(LEVELS) + 1);
    let seen = provider.seen.into_inner().unwrap();
    assert_eq!(DEEP, 64);
    for depth in 0..=LEVELS {
        let (nowhere, found) = seen[&depth];
        assert_eq!(
            nowhere,
            depth.min(DEEP - 1) as usize + 1,
            "{depth} levels down"
        );
        assert_eq!(found, [true; 3], "{depth} levels down");
    }
}

/// A chain of in-memory handles `levels` deep below `root`, each made
/// deep as the walk makes it ([`DirHandle::deepen`]) with `held`, the
/// directory `n` levels below the root numbered `(7, number(n))`.
fn handles(
    root: Arc<DirHandle>,
    levels: u32,
    number: impl Fn(u32) -> u64,
    held: &Arc<DeepDirs>,
) -> Vec<Arc<DirHandle>> {
    let mut chain = vec![root];
    for _ in 0..levels {
        let parent = chain.last().unwrap();
        let mut handle = DirHandle::below(Arc::clone(parent), "d");
        (handle.dev, handle.ino) = (7, number(handle.depth()));
        handle.deepen(parent, held);
        chain.push(Arc::new(handle));
    }
    chain
}

/// The most directories the search for a deep directory at a given depth
/// passes ([`DirHandle::deep_at`]), down a chain 10,000 deep: about three
/// for each doubling of the distance.
const SKIPS_10K: usize = 42;

/// P5-WALK-16: a deep directory's identity is held from its handle's making
/// to its drop, once for each handle, with the handle's depth; the search
/// for the deep directory on a path at a given depth finds it, passing at
/// most a few dozen directories, and the test of a deep directory compares
/// 64 directories one by one, and then looks only at those the walk holds
/// with the identity it looks for. Handles built in memory, a chain 10,000
/// deep.
#[test]
fn p5_walk_16_a_deep_directory_is_held_while_its_handle_is() {
    const LEVELS: u32 = 10_000;
    let held = Arc::new(DeepDirs::new());
    let mut chain = handles(
        Arc::new(DirHandle::detached("/chain", 0)),
        LEVELS,
        u64::from,
        &held,
    );
    let dir = chain.pop().unwrap();
    let kept = Arc::clone(&chain[LEVELS as usize / 2]);
    drop(chain);
    // Every level from the 64th down is deep, each sharing what the 64th
    // level started, with the 63rd as the anchor, and skipping up only to
    // deep directories.
    assert_eq!(held.len(), (LEVELS - DEEP + 1) as usize);
    let deep = dir.deep.as_ref().unwrap();
    assert!(Arc::ptr_eq(deep, kept.deep.as_ref().unwrap()));
    assert_eq!(deep.anchor.depth(), DEEP - 1);
    for d in dir.ancestors() {
        assert_eq!(d.deep.is_some(), d.depth() >= DEEP);
        assert_eq!(d.jump.is_some(), d.depth() > DEEP);
        assert!(
            d.jump
                .as_ref()
                .is_none_or(|jump| jump.depth() >= DEEP && jump.depth() < d.depth())
        );
        assert_eq!(
            held.handles((7, u64::from(d.depth()))),
            usize::from(d.depth() >= DEEP)
        );
        // The search for the directory a skip leads to takes the skip.
        if let Some(jump) = d.jump.as_deref() {
            let mut passed = 0;
            let found = d.deep_at(jump.depth(), &mut passed).unwrap();
            assert!(std::ptr::eq(found, jump) && passed == 1, "{}", d.depth());
        }
    }
    // The search for each deep level, from the bottom and from halfway.
    let mut most = 0;
    for from in [&dir, &kept] {
        for depth in DEEP..=LEVELS + 1 {
            let mut passed = 0;
            let found = from.deep_at(depth, &mut passed);
            if depth <= from.depth() {
                let found = found.unwrap();
                assert_eq!((found.depth(), found.ino), (depth, u64::from(depth)));
            } else {
                assert!(found.is_none());
            }
            most = most.max(passed);
        }
        assert!(
            from.deep_at(DEEP - 1, &mut 0).is_none(),
            "above the deep levels"
        );
    }
    assert!(most <= SKIPS_10K, "{most} directories passed");
    // A directory on no path: the 64 above the 64th level, one by one.
    let nowhere = u64::from(LEVELS) + 1;
    let mut looked = 0;
    assert!(!dir.search((7, nowhere), &mut looked));
    assert_eq!(looked, DEEP as usize);
    for depth in [1, 62, 63, 64, 65, 5_000, LEVELS - 1, LEVELS] {
        let mut looked = 0;
        assert!(
            dir.search((7, u64::from(depth)), &mut looked),
            "{depth} levels down"
        );
        assert!(
            looked <= DEEP as usize + SKIPS_10K,
            "{depth} levels down: {looked}"
        );
    }
    // A second handle of the bottom's directory, beside it (a bind mount):
    // held twice, and still held once that handle is dropped.
    let parent = Arc::clone(dir.parent.as_ref().unwrap());
    let mut twin = DirHandle::below(Arc::clone(&parent), "twin");
    (twin.dev, twin.ino) = (7, u64::from(LEVELS));
    twin.deepen(&parent, &held);
    drop(parent);
    assert!(!twin.on_path(7, nowhere));
    assert!(twin.on_path(7, u64::from(LEVELS)), "the twin is itself");
    assert_eq!(held.len(), (LEVELS - DEEP + 1) as usize);
    assert_eq!(held.handles((7, u64::from(LEVELS))), 2);
    drop(twin);
    assert_eq!(held.handles((7, u64::from(LEVELS))), 1);
    // Dropped, each handle lets its directory go: those below the kept
    // handle, then the rest.
    drop(dir);
    assert_eq!(held.handles((7, u64::from(LEVELS))), 0);
    assert_eq!(held.len(), (LEVELS / 2 - DEEP + 1) as usize);
    drop(kept);
    assert_eq!(held.len(), 0);
}

/// P5-WALK-16: a chain the walk holds twice at once, as it holds a chain
/// read both where it lies and through a link to its top further down
/// under `--follow-symlinks`, or through a bind mount of it, costs each
/// test about what one held once does. The second chain starts 3,000
/// levels down another branch with the identity of the first's top, so
/// each of its directories has that of a directory of the first 3,000
/// levels higher, which the table gives with its depth too; the test of a
/// directory of the first chain at the second's bottom looks at the 64 it
/// compares one by one and a few dozen more, where comparing the deep part
/// one by one would look at every directory above.
#[test]
fn p5_walk_16_a_chain_held_twice_costs_each_test_no_more() {
    const LEVELS: u32 = 10_000;
    const SHIFT: u32 = 3_000;
    let held = Arc::new(DeepDirs::new());
    let root = Arc::new(DirHandle::detached("/twice", 0));
    let first = handles(Arc::clone(&root), LEVELS, u64::from, &held);
    let mut branch = handles(root, SHIFT, |n| u64::from(n) + 1_000_000, &held);
    let second = handles(
        branch.pop().unwrap(),
        LEVELS - SHIFT,
        |n| u64::from(n - SHIFT),
        &held,
    );
    drop(branch);
    let (top, bottom) = (first.last().unwrap(), second.last().unwrap());
    assert_eq!((top.depth(), bottom.depth()), (LEVELS, LEVELS));
    for depth in DEEP..=LEVELS {
        // The first chain's directory `depth` levels down is on the second
        // chain's path `SHIFT` levels lower, if the second is that deep.
        let mut looked = 0;
        let on = bottom.search((7, u64::from(depth)), &mut looked);
        assert_eq!(on, depth + SHIFT <= LEVELS, "{depth} levels down");
        assert!(
            looked <= DEEP as usize + 2 * SKIPS_10K,
            "{depth} levels down: {looked}"
        );
        let mut looked = 0;
        assert!(top.search((7, u64::from(depth)), &mut looked));
        assert!(
            looked <= DEEP as usize + 2 * SKIPS_10K,
            "{depth} levels down: {looked}"
        );
        assert!(!top.on_path(7, u64::from(depth) + 1_000_000));
    }
    // Dropped, the first chain lets its directories go, and the second's
    // are found as before at their own depths.
    drop(first);
    let bottom = second.last().unwrap();
    for depth in DEEP..=LEVELS {
        let ident = (7, u64::from(depth));
        let second_holds = depth + SHIFT <= LEVELS;
        assert_eq!(bottom.on_path(ident.0, ident.1), second_holds, "{depth}");
        assert_eq!(held.handles(ident), usize::from(second_holds), "{depth}");
    }
    drop(second);
    assert_eq!(held.len(), 0);
}

/// P5-WALK-16: the table of deep directories tells devices apart. A second
/// chain on another device, 3,000 levels down another branch, has the
/// first chain's inode numbers, as a snapshot of a subvolume has its
/// source's. Built level by level as the walk builds it, each directory's
/// test of the next one, which no handle holds yet, compares the 64
/// directories at the top of its path and looks at nothing more, though
/// the first chain holds that inode number higher up on its own device.
#[test]
fn p5_walk_16_the_table_tells_devices_apart() {
    const LEVELS: u32 = 5_000;
    const SHIFT: u32 = 3_000;
    let held = Arc::new(DeepDirs::new());
    let root = Arc::new(DirHandle::detached("/devices", 0));
    let first = handles(Arc::clone(&root), LEVELS, u64::from, &held);
    let mut branch = handles(root, SHIFT, |n| u64::from(n) + 1_000_000, &held);
    let mut dir = branch.pop().unwrap();
    drop(branch);
    for n in 1..=LEVELS {
        // The walk tests a directory it lists before it makes its handle.
        let next = (8, u64::from(n));
        let mut looked = 0;
        assert!(!dir.search(next, &mut looked), "{n}");
        assert_eq!(
            looked, DEEP as usize,
            "the test of level {n} of the second chain"
        );
        let mut handle = DirHandle::below(Arc::clone(&dir), "d");
        (handle.dev, handle.ino) = next;
        handle.deepen(&dir, &held);
        dir = Arc::new(handle);
    }
    assert_eq!(dir.depth(), SHIFT + LEVELS);
    for n in DEEP..=LEVELS {
        assert!(dir.on_path(8, u64::from(n)), "{n} on the second device");
        assert!(!dir.on_path(7, u64::from(n)), "{n} on the first device");
    }
    drop((first, dir));
    assert_eq!(held.len(), 0);
}

/// P5-WALK-16: the table of deep directories keeps the depth of each
/// handle of a directory until that handle lets it go, in any order.
#[test]
fn p5_walk_16_the_table_keeps_each_handles_depth_until_it_lets_go() {
    let depths = |held: &DeepDirs, ident| {
        let mut found = Vec::new();
        held.any_depth(ident, |depth| {
            found.push(depth);
            false
        });
        found.sort_unstable();
        found
    };
    let (x, y) = ((7, 1), (7, 2));
    for order in [
        [70, 80, 90],
        [70, 90, 80],
        [80, 70, 90],
        [80, 90, 70],
        [90, 70, 80],
        [90, 80, 70],
    ] {
        let held = DeepDirs::new();
        for depth in [70, 80, 90] {
            held.hold(x, depth);
        }
        held.hold(y, 80);
        let mut left = vec![70, 80, 90];
        for depth in order {
            assert_eq!(depths(&held, x), left, "{order:?}");
            held.release(x, depth);
            left.retain(|&other| other != depth);
            assert_eq!(depths(&held, x), left, "{order:?}");
            assert_eq!(held.handles(x), left.len(), "{order:?}");
        }
        assert_eq!(depths(&held, y), [80]);
        assert_eq!(held.len(), 1);
    }
}

/// Reads like a provider of a wide directory that streams: the first `keep`
/// children as entries, flushed every 7, the rest as names left for later,
/// flushed every 1,500 (not a multiple of a stat batch). With `fail`, the
/// read of `wide` ends with that error after flushing; with `cancel`, the
/// flag is set once its first flush has returned.
struct Streaming<'a> {
    inner: &'a MemProvider,
    keep: usize,
    fail: Option<i32>,
    cancel: Option<&'a AtomicBool>,
}

impl Provider for Streaming<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn read_dir_streaming(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
        flush: &mut Flush<'_>,
    ) -> io::Result<()> {
        let mut all = Vec::new();
        self.inner.read_dir(dir, opts, &mut all, errs)?;
        let mut flush =
            |out: &mut Vec<Entry>, errs: &mut Vec<ScanError>, later: &mut Vec<NameRef>| {
                flush(out, errs, later);
                if let Some(cancel) = self.cancel {
                    cancel.store(true, Ordering::Relaxed);
                }
            };
        for (i, entry) in all.into_iter().enumerate() {
            if i < self.keep {
                out.push(entry);
                if out.len() == 7 {
                    flush(out, errs, later);
                }
            } else {
                later.push(entry.name);
                if later.len() == 1_500 {
                    flush(out, errs, later);
                }
            }
        }
        match self.fail {
            Some(errno) if dir.path().ends_with("wide") => Err(io::Error::from_raw_os_error(errno)),
            _ => Ok(()),
        }
    }

    fn stat_names(
        &self,
        dir: &DirHandle,
        names: &[NameRef],
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let wanted: HashSet<&NameRef> = names.iter().collect();
        let mut all = Vec::new();
        self.inner.read_dir(dir, opts, &mut all, errs)?;
        out.extend(all.into_iter().filter(|entry| wanted.contains(&entry.name)));
        Ok(())
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

#[test]
fn p1_test_01_a_streamed_directory_arrives_whole_and_closes_last() {
    let mut tree = MemProvider::new("/mem");
    for i in 0..20_000 {
        tree.file(format!("wide/f{i}"), 10);
    }
    for i in 0..3 {
        tree.file(format!("wide/sub{i}/inside"), 1);
    }
    for keep in [0, 100, 30_000] {
        let provider = Streaming {
            inner: &tree,
            keep,
            fail: None,
            cancel: None,
        };
        let opts = WalkOptions {
            threads: 4,
            ..WalkOptions::default()
        };
        let (result, events) = walk_events(&provider, tree.root_path(), &opts);
        let summary = result.unwrap();
        // replay checks that every entry follows its parent and precedes
        // the parent's close, and that each directory closes once.
        let (paths, _) = replay(tree.root_path(), &events);
        assert_eq!(
            sorted(paths.iter().map(PathBuf::as_path)),
            sorted(tree.paths()),
            "keep {keep}"
        );
        assert_eq!(summary.entries, tree.entry_count() as u64, "keep {keep}");
    }
}

#[test]
fn p1_test_01_a_read_failing_after_a_flush_closes_with_its_errno() {
    let mut tree = MemProvider::new("/mem");
    for i in 0..5_000 {
        tree.file(format!("wide/f{i}"), 10);
    }
    // With names left for later, the last stat job closes the directory;
    // without, the read's own last batch does.
    for keep in [20, 3_000, 30_000] {
        let provider = Streaming {
            inner: &tree,
            keep,
            fail: Some(libc::EACCES),
            cancel: None,
        };
        let (result, events) = walk_events(&provider, tree.root_path(), &WalkOptions::default());
        result.unwrap();
        let (_, dirs) = replay(tree.root_path(), &events);
        let wide = id_of(&dirs, "/mem/wide");
        let closed = events.iter().find_map(|e| match e {
            ScanEvent::DirClosed { dir, errno } if *dir == wide => Some(*errno),
            _ => None,
        });
        assert_eq!(closed, Some(Some(libc::EACCES)), "keep {keep}");
    }
}

#[test]
fn p1_test_01_names_up_to_22_bytes_are_held_in_place() {
    assert_eq!(std::mem::size_of::<NameRef>(), 24);
    let short = NameRef::from("f0131638");
    let edge = NameRef::from("exactly-twenty-two-byt");
    let long = NameRef::from("a-name-longer-than-twenty-two-bytes");
    assert_eq!(edge.as_bytes().len(), 22);
    for name in [&short, &edge, &long] {
        assert_eq!(NameRef::new(name.as_bytes()), *name);
    }
    // Order, equality and hashing are by bytes, whichever way a name is
    // held.
    let mut names = vec![long.clone(), short.clone(), edge.clone()];
    names.sort();
    assert_eq!(names, [long.clone(), edge.clone(), short.clone()]);
    let set: HashSet<NameRef> = [short.clone(), NameRef::new(b"f0131638")].into();
    assert_eq!(set.len(), 1);
    assert_eq!(
        format!("{long:?}"),
        "\"a-name-longer-than-twenty-two-bytes\""
    );
}

#[test]
fn p1_test_01_a_directory_vanishing_after_a_flush_is_reported() {
    let mut tree = MemProvider::new("/mem");
    for i in 0..5_000 {
        tree.file(format!("wide/f{i}"), 10);
    }
    // With names left for later (keep 20) the last stat job closes the
    // directory; without (keep 30,000) the read's own last batch does.
    for keep in [20, 30_000] {
        let provider = Streaming {
            inner: &tree,
            keep,
            fail: Some(libc::ENOENT),
            cancel: None,
        };
        let (result, events) = walk_events(&provider, tree.root_path(), &WalkOptions::default());
        let summary = result.unwrap();
        let (_, dirs) = replay(tree.root_path(), &events);
        let wide = id_of(&dirs, "/mem/wide");
        let vanished = events
            .iter()
            .filter(|e| matches!(e, ScanEvent::Vanished { dir, name: None } if *dir == wide))
            .count();
        assert_eq!((vanished, summary.vanished), (1, 1), "keep {keep}");
    }
}

#[test]
fn p1_test_01_a_cancel_during_a_streamed_read_ends_the_walk() {
    let mut tree = MemProvider::new("/mem");
    for i in 0..5_000 {
        tree.file(format!("wide/f{i}"), 10);
    }
    // The first flush sends stat jobs (keep 0: one batch of the 1,500 names
    // it carries, which a worker may still read) or 7 entries (keep 100).
    for (keep, most) in [(0, STAT_BATCH), (100, 7)] {
        let cancel = Arc::new(AtomicBool::new(false));
        let provider = Streaming {
            inner: &tree,
            keep,
            fail: None,
            cancel: Some(&cancel),
        };
        let opts = WalkOptions {
            threads: 4,
            cancel: Arc::clone(&cancel),
            ..WalkOptions::default()
        };
        let (result, events) = walk_events(&provider, tree.root_path(), &opts);
        assert!(
            matches!(result, Err(WalkError::Cancelled)),
            "keep {keep}: {result:?}"
        );
        // Nothing after the first flush is sent, and the directory never
        // closes: the walk is ending. Every entry below the root is inside
        // wide, which is not looked up by its own entry: the walk stops with
        // batches still queued, so the batch that lists wide can be dropped
        // too, when a worker reads wide before the sink receives it.
        let inside = events
            .iter()
            .filter(|e| matches!(e, ScanEvent::Entry(entry) if entry.parent != DirId::ROOT))
            .count();
        assert!(inside <= most, "keep {keep}: {inside} entries of wide");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ScanEvent::DirClosed { dir, .. } if *dir != DirId::ROOT)),
            "keep {keep}: wide closed after the cancel"
        );
    }
}

/// P5-WALK-04: P1-WALK-03's wide directory, read by four workers.
fn wide_walk(counters: Counters) -> (MemProvider, WalkSummary) {
    let mut tree = MemProvider::new("/mem");
    for i in 0..20_000 {
        tree.file(format!("wide/f{i}"), 10);
    }
    let provider = Splitting {
        inner: &tree,
        keep: 100,
        fail_stats: false,
        batches: Mutex::new(Vec::new()),
        gate: Gate::new(4),
    };
    let opts = WalkOptions {
        threads: 4,
        counters,
        ..WalkOptions::default()
    };
    let (result, _) = walk_events(&provider, tree.root_path(), &opts);
    let summary = result.unwrap();
    (tree, summary)
}

#[test]
fn p5_walk_04_a_default_walk_counts_nothing() {
    let (_, summary) = wide_walk(Counters::Off);
    assert_eq!(summary.workers, []);
    assert_eq!(summary.phases, None);
}

#[test]
fn p5_walk_04_each_worker_counts_the_entries_it_delivered() {
    let (tree, summary) = wide_walk(Counters::Workers);
    assert_eq!(summary.workers.len(), 4, "one figure a worker");
    let delivered: u64 = summary.workers.iter().map(|w| w.entries).sum();
    // The root is read by the walk itself, before the workers start.
    assert_eq!(delivered, tree.entry_count() as u64 - 1);
    assert!(
        summary.workers.iter().all(|w| w.entries > 0),
        "every worker read some of the batches: {:?}",
        summary.workers
    );
    // MemProvider cannot tell listing from reading attributes.
    assert_eq!(summary.phases, None);
}

#[test]
fn p5_walk_04_listing_times_alone_count_nothing_where_the_provider_cannot_tell() {
    let (_, summary) = wide_walk(Counters::Listing);
    assert_eq!(summary.workers, []);
    assert_eq!(summary.phases, None);
}

/// Adds a listing time and a stat time for every directory it reads, as
/// Linux's provider does, after taking `pause` in the read.
struct Phased<'a> {
    inner: &'a MemProvider,
    pause: Duration,
    asked: AtomicBool,
}

impl Provider for Phased<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        thread::sleep(self.pause);
        if opts.counters != Counters::Off {
            self.asked.store(true, Ordering::Relaxed);
            counters::add(|tally| {
                tally.listing += Duration::from_micros(10);
                tally.stat += Duration::from_micros(30);
            });
        }
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn times_listing(&self) -> bool {
        true
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

#[test]
fn p5_walk_04_a_provider_that_times_listing_reports_both_times() {
    let mut tree = MemProvider::new("/mem");
    for i in 0..40 {
        tree.file(format!("d{i}/f"), 10);
    }
    let provider = Phased {
        inner: &tree,
        pause: Duration::from_millis(2),
        asked: AtomicBool::new(false),
    };
    let mut opts = WalkOptions {
        threads: 3,
        ..WalkOptions::default()
    };
    let summary = walk_with(&provider, tree.root_path(), &opts, |_| {}).unwrap();
    assert_eq!(summary.phases, None, "not asked for");
    assert!(!provider.asked.load(Ordering::Relaxed));

    // The root and its forty directories, each read once.
    let reads = 41;
    let phases = Some(WalkPhases {
        listing: Duration::from_micros(10) * reads,
        stat: Duration::from_micros(30) * reads,
    });
    opts.counters = Counters::Listing;
    let summary = walk_with(&provider, tree.root_path(), &opts, |_| {}).unwrap();
    assert_eq!(summary.dirs, u64::from(reads));
    assert_eq!(summary.phases, phases);
    assert_eq!(summary.workers, [], "-v's counters leave the workers out");

    opts.counters = Counters::Workers;
    let summary = walk_with(&provider, tree.root_path(), &opts, |_| {}).unwrap();
    assert_eq!(summary.phases, phases);
    assert_eq!(summary.workers.len(), 3);
    // Busy time is the time inside the reads, each of which pauses.
    let busy: Duration = summary.workers.iter().map(|w| w.busy).sum();
    assert!(busy >= Duration::from_millis(2) * reads, "{busy:?}");
}

#[test]
fn p5_walk_04_busy_time_leaves_out_the_walks_flushes() {
    let timer = counters::Timer::start();
    let flushing = counters::Flushing::start();
    thread::sleep(Duration::from_millis(60));
    flushing.stop();
    assert!(
        timer.elapsed() < Duration::from_millis(40),
        "{:?}",
        timer.elapsed()
    );
    thread::sleep(Duration::from_millis(5));
    assert!(timer.elapsed() >= Duration::from_millis(5));
    counters::take();
}

/// Records, for each directory read, the bytes its handle holds and the
/// bytes of every handle from it up to the root, all alive while it is read.
struct Footprint<'a> {
    inner: &'a MemProvider,
    /// By depth: the handle's bytes, and its chain's.
    held: Mutex<HashMap<u32, (usize, usize)>>,
}

impl Provider for Footprint<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let chain = dir.ancestors().map(DirHandle::footprint).sum();
        self.held
            .lock()
            .unwrap()
            .insert(dir.depth(), (dir.footprint(), chain));
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

#[test]
fn p5_walk_05_handle_bytes_grow_linearly_with_depth() {
    // A chain of one-byte names, as the audit's 20,000-deep tree, 3,000
    // deep: a handle keeps its parent, so the whole chain is alive while
    // the bottom is read. Each level must add the same bytes.
    const DEPTH: u32 = 3_000;
    let mut tree = MemProvider::new("/mem");
    tree.dir(std::iter::repeat_n("d", DEPTH as usize).collect::<PathBuf>());
    let provider = Footprint {
        inner: &tree,
        held: Mutex::default(),
    };
    let summary = walk_with(&provider, tree.root_path(), &WalkOptions::default(), |_| {}).unwrap();
    assert_eq!(summary.dirs, u64::from(DEPTH) + 1);
    assert_eq!(summary.unreadable_dirs, 0, "every level read by its path");
    let held = provider.held.into_inner().unwrap();
    let (root, _) = held[&0];
    let (one, _) = held[&1];
    let (bottom, chain) = held[&DEPTH];
    assert_eq!(
        bottom, one,
        "a handle {DEPTH} levels down holds {bottom} bytes, one a level down {one}"
    );
    assert_eq!(
        chain,
        root + one * DEPTH as usize,
        "the chain {DEPTH} levels down holds {chain} bytes"
    );
    // Its fields and a name held in place: no path.
    assert!(one <= 256, "a handle holds {one} bytes");
}

#[test]
fn p5_walk_05_a_chain_of_200000_handles_drops_on_a_worker_stack() {
    // The walk's workers run on a thread's default 2 MiB stack. A chain of
    // handles dropped field by field takes a stack frame a level; this one
    // is built in memory, since one this deep on disk would take hours to
    // make.
    const DEPTH: usize = 200_000;
    let dropped = thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(|| {
            let mut dir = Arc::new(DirHandle::detached("/chain", 0));
            let mut kept = None;
            for depth in 1..=DEPTH {
                dir = Arc::new(DirHandle::below(dir, "d"));
                if depth == DEPTH / 2 {
                    kept = Some(Arc::clone(&dir));
                }
            }
            drop(dir);
            // A handle something else holds stops the drop: it and every
            // handle above it are left whole.
            let kept = kept.unwrap();
            assert_eq!(Arc::strong_count(&kept), 1);
            assert_eq!(kept.ancestors().count(), DEPTH / 2 + 1);
            drop(kept);
        })
        .unwrap()
        .join();
    assert!(dropped.is_ok(), "the drop panicked");
}

#[test]
fn p5_walk_05_globs_below_a_followed_link_match_the_path_it_was_reached_by() {
    // A directory reached through a followed link is read from where the
    // link leads, and matched by the link's own path: two levels down,
    // `via/sub/drop` is left out and `real/sub/drop` is not.
    let mut tree = MemProvider::new("/t");
    tree.file("real/sub/drop/a", 10)
        .file("real/sub/keep/b", 10)
        .link("via", "real");
    let drop = globset::GlobBuilder::new("via/sub/drop")
        .literal_separator(true)
        .build()
        .unwrap();
    let opts = WalkOptions {
        follow_symlinks: true,
        excludes: crate::glob::Set::new([&drop], crate::glob::Limits::Shell).unwrap(),
        ..WalkOptions::default()
    };
    let (result, events) = walk_events(&tree, tree.root_path(), &opts);
    result.unwrap();
    let (paths, dirs) = replay(tree.root_path(), &events);
    let skipped: Vec<(&Path, Skip)> = events
        .iter()
        .filter_map(|event| match event {
            ScanEvent::Skipped { dir, reason, .. } => Some((dirs[dir].as_path(), *reason)),
            _ => None,
        })
        .collect();
    assert_eq!(
        skipped,
        [(Path::new("/t/via/sub/drop"), Skip::Excluded)],
        "{paths:?}"
    );
    for read in ["/t/via/sub/keep/b", "/t/real/sub/drop/a"] {
        assert!(paths.contains(&PathBuf::from(read)), "{read}: {paths:?}");
    }
    assert!(!paths.contains(&PathBuf::from("/t/via/sub/drop/a")));
}

/// P5-CORE-10: what `clean` asks of each item. The test's own file and
/// folder are no mount point; `/dev` is one on both systems (devfs,
/// devtmpfs); `/`, which has no directory, is the caller's to judge.
#[test]
fn p5_core_10_a_plain_entry_is_no_mount_point_and_dev_is_one() {
    let env = duscope_testkit::TestEnv::new();
    let dir = std::fs::canonicalize(env.tmp_dir()).unwrap();
    std::fs::create_dir(dir.join("sub")).unwrap();
    std::fs::write(dir.join("file"), b"x").unwrap();
    for (path, expected) in [
        (dir.join("sub"), false),
        (dir.join("file"), false),
        (PathBuf::from("/dev"), true),
        (PathBuf::from("/"), false),
    ] {
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert_eq!(is_mount_point(&path, &meta), expected, "{}", path.display());
    }
}

thread_local! {
    /// P5-WALK-08: the id a walk started on this thread gives the first
    /// directory below its root, in place of 1, so a test can run out of
    /// ids without numbering four billion directories.
    pub(crate) static FIRST_DIR: Cell<u32> = const { Cell::new(1) };
    /// P5-WALK-19: the work of the hard-linked folders' rounds of the walks
    /// on this thread: the folders each round looks at, and their links.
    pub(crate) static RESOLVE_STEPS: Cell<usize> = const { Cell::new(0) };
}

/// Walks `root` with `threads` workers and `left` directory ids, the
/// root's aside.
fn walk_with_ids_left(
    provider: &dyn Provider,
    root: &str,
    left: u32,
    threads: usize,
) -> Result<WalkSummary, WalkError> {
    let opts = WalkOptions {
        threads,
        ..WalkOptions::default()
    };
    let before = FIRST_DIR.replace(u32::MAX - left);
    let result = walk_with(provider, Path::new(root), &opts, |_| {});
    FIRST_DIR.set(before);
    result
}

/// P5-WALK-08: the job that runs out of ids drops a directory's batch, and
/// its close or the rest of its read. When it is the walk's last job,
/// `Finished` comes all the same, and the walk must still fail.
#[test]
fn p5_walk_08_a_walk_out_of_ids_never_answers_ok() {
    // `wide` holds 20 directories, and 5 ids are left for them.
    let mut tree = MemProvider::new("/mem");
    for i in 0..20 {
        tree.dir(format!("wide/d{i}"));
    }
    let streaming = |keep| Streaming {
        inner: &tree,
        keep,
        fail: None,
        cancel: None,
    };
    let (chunks, names) = (streaming(30_000), streaming(0));
    // Where the ids run out: in the root's own read, before anything is
    // sent; and below the root, where `wide` takes an id first, in a chunk
    // a streamed read flushes (every 7 entries) and in the stat job of the
    // names a read left for later.
    let cases: [(&str, &dyn Provider, &str, u32); 3] = [
        ("the root's read", &tree, "/mem/wide", 5),
        ("a streamed chunk", &chunks, "/mem", 1 + 5),
        ("a stat job", &names, "/mem", 1 + 5),
    ];
    let mut answered = Vec::new();
    for (case, provider, root, left) in cases {
        for threads in [1, 4] {
            let result = walk_with_ids_left(provider, root, left, threads);
            if !matches!(result, Err(WalkError::TooManyDirectories)) {
                answered.push(format!("{case}, {threads} workers: {result:?}"));
            }
        }
    }
    assert!(answered.is_empty(), "{answered:#?}");
}

/// A [`Mounted`] whose mount at `autofs` is an automounter's (type
/// `autofs`), whose listing marks no mount's root where `marks_roots` is
/// false (Linux before 5.8, where a crossing is known by its mount id
/// alone), and which records, for each directory read, whether the walk
/// opened it as an automount point and as on an automounter's mount.
struct Automounter<'a> {
    inner: &'a Mounted<'a>,
    autofs: &'static str,
    marks_roots: bool,
    read: Mutex<HashMap<PathBuf, (bool, bool)>>,
}

impl Automounter<'_> {
    fn fix(&self, entry: &mut Entry) {
        if !self.marks_roots {
            entry.flags.remove(Flags::MOUNT_ROOT);
            if entry.boundary == Boundary::Mount {
                entry.boundary = Boundary::None;
            }
        }
    }

    fn typed(&self, path: &Path, mut volume: VolumeInfo) -> VolumeInfo {
        if self
            .inner
            .mount_of(path)
            .is_some_and(|m| m.path == self.autofs)
        {
            volume.fs_type = "autofs".to_owned();
        }
        volume
    }
}

impl Provider for Automounter<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.read
            .lock()
            .unwrap()
            .insert(dir.path(), (dir.automount, dir.on_automounter));
        let start = out.len();
        self.inner.read_dir(dir, opts, out, errs)?;
        for entry in &mut out[start..] {
            self.fix(entry);
        }
        Ok(())
    }

    fn untriggered_automount(&self, entry: &Entry) -> bool {
        self.inner.untriggered_automount(entry)
    }

    fn skip(&self, dir: &DirHandle, entry: &Entry, opts: &WalkOptions) -> Option<Skip> {
        self.inner.skip(dir, entry, opts)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        Ok(self.typed(path, self.inner.volume(path)?))
    }

    fn mount_info(&self, path: &Path, dev: u64) -> io::Result<VolumeInfo> {
        Ok(self.typed(path, self.inner.mount_info(path, dev)?))
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        let mut entry = self.inner.root(path, opts)?;
        self.fix(&mut entry);
        Ok(entry)
    }
}

/// An autofs mount the walk enters (`--include-network`): its root, a
/// direct map's point, and the keys an indirect map lists in it are opened
/// as automount points, whose open mounts what is then read; a share
/// already mounted on a key, and anything on another mount, is not. The
/// same where the listing marks no mount's root and the walk knows the
/// crossing by its mount id alone.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn p5_sec_12_the_walk_opens_an_autofs_mount_and_its_keys_as_automount_points() {
    let mut tree = MemProvider::new("/mem");
    tree.file("auto/key/f", 1)
        .file("auto/mounted/sub/f", 1)
        .file("disk/d/f", 1);
    let mounted = Mounted::new(
        &tree,
        vec![
            row("/mem", 1, VolumeClass::Local),
            row("/mem/auto", 2, VolumeClass::Network),
            row("/mem/auto/mounted", 3, VolumeClass::Network),
            row("/mem/disk", 4, VolumeClass::Local),
        ],
    );
    let opts = WalkOptions {
        include_network: true,
        ..WalkOptions::default()
    };
    for marks_roots in [true, false] {
        let provider = Automounter {
            inner: &mounted,
            autofs: "/mem/auto",
            marks_roots,
            read: Mutex::new(HashMap::new()),
        };
        walk_events(&provider, tree.root_path(), &opts).0.unwrap();
        let read = provider.read.into_inner().unwrap();
        // (opened as an automount point, on an automounter's mount)
        let expected = [
            ("/mem", (false, false)),
            ("/mem/auto", (true, true)),
            ("/mem/auto/key", (true, true)),
            ("/mem/auto/mounted", (false, false)),
            ("/mem/auto/mounted/sub", (false, false)),
            ("/mem/disk", (false, false)),
            ("/mem/disk/d", (false, false)),
        ];
        for (path, answer) in expected {
            assert_eq!(
                read.get(Path::new(path)),
                Some(&answer),
                "{path}, mount roots marked: {marks_roots}"
            );
        }
    }
}

/// The kinds of the entries a walk delivered, by path.
fn kinds(root: &Path, events: &[ScanEvent]) -> Vec<(PathBuf, Kind)> {
    let (paths, _) = replay(root, events);
    let kinds = events.iter().filter_map(|event| match event {
        ScanEvent::Entry(entry) => Some(entry.kind),
        _ => None,
    });
    paths.into_iter().zip(kinds).collect()
}

/// `levels` + 1 directories outside the scanned tree, `L0` holding a
/// file and each `L<i>` two links, `a` and `b`, to `L<i-1>`; the scan root
/// holds one link, `top`, to the last. Following every link reads `L0`
/// once per path to it: 2^levels times.
fn link_ladder(levels: u32) -> MemProvider {
    let mut tree = MemProvider::new("/t");
    tree.dir("scan").file("lib/L0/file", 4096);
    for i in 1..=levels {
        let below = format!("../L{}", i - 1);
        tree.link(format!("lib/L{i}/a"), &below)
            .link(format!("lib/L{i}/b"), &below);
    }
    tree.link("scan/top", format!("../lib/L{levels}"));
    tree
}

/// P5-CORE-17: under `--follow-symlinks` a tree of links is walked once per
/// directory it leads to, not once per path: 15 directories, each but the
/// last holding two links to the next, which once read 32,767 directories
/// below `top`, read 15. At each level the first link is followed and the
/// second, to a directory already met, stays a link.
#[test]
fn p5_core_17_a_tree_of_links_is_walked_once_per_directory() {
    let levels = 14;
    let tree = link_ladder(levels);
    let root = Path::new("/t/scan");
    let opts = WalkOptions {
        follow_symlinks: true,
        ..WalkOptions::default()
    };
    let (result, events) = walk_events(&tree, root, &opts);
    let summary = result.unwrap();
    let found = kinds(root, &events);
    let count = |kind: Kind| found.iter().filter(|(_, k)| *k == kind).count();
    // The root, `top` and one directory per level below it.
    assert_eq!(count(Kind::Dir), 2 + levels as usize, "{found:?}");
    assert_eq!(count(Kind::File), 1, "{found:?}");
    assert_eq!(count(Kind::Symlink), levels as usize, "{found:?}");
    assert_eq!(
        (summary.dirs, summary.entry_errors),
        (2 + u64::from(levels), 0)
    );
    let mut deepest = PathBuf::from("/t/scan/top");
    for _ in 0..levels {
        deepest.push("a");
    }
    assert!(
        found.contains(&(deepest.join("file"), Kind::File)),
        "{found:?}"
    );
    // Without --follow-symlinks, `top` is a link and nothing more.
    let (result, events) = walk_events(&tree, root, &WalkOptions::default());
    result.unwrap();
    assert_eq!(
        kinds(root, &events),
        [
            (root.to_owned(), Kind::Dir),
            (root.join("top"), Kind::Symlink)
        ]
    );
}

/// Two links to one directory outside the tree: it is read once, through
/// the first, and the second stays a link.
#[test]
fn p5_core_17_two_links_to_one_directory_read_it_once() {
    let mut tree = MemProvider::new("/t");
    tree.file("lib/d/f", 10)
        .link("scan/x", "../lib/d")
        .link("scan/y", "../lib/d");
    let root = Path::new("/t/scan");
    let opts = WalkOptions {
        follow_symlinks: true,
        ..WalkOptions::default()
    };
    let (result, events) = walk_events(&tree, root, &opts);
    result.unwrap();
    assert_eq!(
        kinds(root, &events),
        [
            (root.to_owned(), Kind::Dir),
            (root.join("x"), Kind::Dir),
            (root.join("y"), Kind::Symlink),
            (root.join("x/f"), Kind::File),
        ]
    );
}

/// One link to a directory and another to a directory inside it, in either
/// order, on one thread and on several: the inner directory is read once,
/// through whichever reaches it first, and left out where the other would
/// list it.
#[test]
fn p5_core_17_a_directory_reached_through_two_links_is_read_once_in_any_order() {
    for (first, second) in [("x", "y"), ("y", "x")] {
        let mut tree = MemProvider::new("/t");
        tree.file("lib/T/own", 10).file("lib/T/sub/f", 10);
        for name in [first, second] {
            let target = if name == "x" {
                "../lib/T"
            } else {
                "../lib/T/sub"
            };
            tree.link(format!("scan/{name}"), target);
        }
        let root = Path::new("/t/scan");
        for threads in [1, 4] {
            let opts = WalkOptions {
                follow_symlinks: true,
                threads,
                ..WalkOptions::default()
            };
            let (result, events) = walk_events(&tree, root, &opts);
            result.unwrap();
            let found = kinds(root, &events);
            let files: Vec<&PathBuf> = found
                .iter()
                .filter(|(_, kind)| *kind == Kind::File)
                .map(|(path, _)| path)
                .collect();
            assert_eq!(
                files.len(),
                2,
                "{first} first, {threads} threads: {found:?}"
            );
            assert!(files.contains(&&root.join("x/own")), "{found:?}");
            let read = [root.join("x/sub/f"), root.join("y/f")];
            assert_eq!(
                read.iter().filter(|path| files.contains(path)).count(),
                1,
                "{first} first, {threads} threads: {found:?}"
            );
        }
    }
}

/// A link into the scanned tree still reads what it leads to beside the
/// tree's own copy, and the tree's own directories are read where they
/// lie whatever links lead to them.
#[test]
fn p5_core_17_a_link_into_the_tree_reads_its_target_beside_the_tree() {
    let mut tree = MemProvider::new("/t");
    tree.file("real/sub/f", 10)
        .link("via", "real")
        .link("again", "real");
    let opts = WalkOptions {
        follow_symlinks: true,
        ..WalkOptions::default()
    };
    let (result, events) = walk_events(&tree, tree.root_path(), &opts);
    result.unwrap();
    let found = kinds(tree.root_path(), &events);
    for (path, kind) in [
        ("/t/real/sub/f", Kind::File),
        ("/t/via/sub/f", Kind::File),
        ("/t/again", Kind::Symlink),
    ] {
        assert!(
            found.contains(&(PathBuf::from(path), kind)),
            "{path}: {found:?}"
        );
    }
    assert_eq!(found.len(), 8, "{found:?}");
}

/// What a walk of a tree with linked folders found: each entry's path and
/// size, each directory it listed without entering and why, and the
/// directories it read (`replay` checks each closes once).
#[derive(Debug, PartialEq, Eq)]
struct LinkWalk {
    entries: Vec<(PathBuf, Kind, u64)>,
    skipped: Vec<(PathBuf, &'static str)>,
    read: Vec<PathBuf>,
    /// The bytes of the files the walk reached, each file counted once by
    /// device and inode, and of the directories but the links it listed.
    bytes: u64,
}

fn link_walk(tree: &MemProvider, opts: &WalkOptions) -> LinkWalk {
    link_walk_at(tree, tree.root_path(), opts)
}

/// [`link_walk`] of `root`, a directory of `tree`.
fn link_walk_at(tree: &MemProvider, root: &Path, opts: &WalkOptions) -> LinkWalk {
    let (result, events) = walk_events(tree, root, opts);
    let summary = result.unwrap();
    let (paths, dirs) = replay(root, &events);
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut by_dir: HashMap<DirId, (PathBuf, u64)> = HashMap::new();
    let mut read = Vec::new();
    let mut skipped = Vec::new();
    let mut bytes = 0;
    let mut paths = paths.into_iter();
    for event in &events {
        match event {
            ScanEvent::Entry(entry) => {
                let path = paths.next().unwrap();
                if let Some(id) = entry.dir {
                    by_dir.insert(id, (path.clone(), entry.apparent));
                } else if seen.insert((entry.dev, entry.ino)) {
                    bytes += entry.apparent;
                }
                entries.push((path, entry.kind, entry.apparent));
            }
            ScanEvent::Skipped { dir, reason, .. } => {
                skipped.push((dirs[dir].clone(), reason.as_str()));
            }
            ScanEvent::DirClosed { dir, .. } => read.push(dirs[dir].clone()),
            _ => {}
        }
    }
    let listed: HashSet<&PathBuf> = skipped.iter().map(|(path, _)| path).collect();
    bytes += by_dir
        .values()
        .filter(|(path, _)| !listed.contains(path))
        .map(|(_, apparent)| apparent)
        .sum::<u64>();
    // A directory listed is closed without being read.
    read.retain(|path| !listed.contains(path));
    assert_eq!(summary.skipped_dirs, skipped.len() as u64);
    entries.sort_by(|a, b| (&a.0, a.2).cmp(&(&b.0, b.2)));
    skipped.sort();
    read.sort();
    LinkWalk {
        entries,
        skipped,
        read,
        bytes,
    }
}

/// A Time Machine tree on HFS+: the folder `data` with three links, the
/// first in the scan's order deep in the tree (so a walk meets it last),
/// and the others near the root.
fn linked_tree() -> MemProvider {
    let mut tree = MemProvider::new("/tm");
    tree.file("a/1/2/3/data/f1", 100)
        .file("a/1/2/3/data/sub/f2", 200)
        .file("b/own", 7)
        .dir_link("b/data", "a/1/2/3/data")
        .dir_link("c/data", "a/1/2/3/data");
    tree
}

#[test]
fn p5_walk_19_a_folder_with_three_links_is_read_once_through_its_first() {
    let tree = linked_tree();
    let walked = link_walk(&tree, &WalkOptions::default());
    let at = |path: &str| PathBuf::from(format!("/tm/{path}"));
    assert_eq!(
        walked.skipped,
        [(at("b/data"), "later_link"), (at("c/data"), "later_link")]
    );
    // The folder is read through its first link, once.
    let data = at("a/1/2/3/data");
    assert!(walked.read.contains(&data), "{:?}", walked.read);
    for later in ["b/data", "c/data"] {
        assert!(!walked.read.contains(&at(later)));
        assert!(
            !walked
                .entries
                .iter()
                .any(|(path, ..)| path.starts_with(at(later)) && path != &at(later))
        );
    }
    // Each file once, under the first link: 100 + 200 + 7 bytes, and each
    // directory's own bytes but the later links'.
    let files: Vec<&PathBuf> = walked
        .entries
        .iter()
        .filter(|(_, kind, _)| *kind == Kind::File)
        .map(|(path, ..)| path)
        .collect();
    assert_eq!(
        files,
        [&data.join("f1"), &data.join("sub/f2"), &at("b/own")]
    );
    assert_eq!(walked.bytes, 307);
    assert_eq!(Skip::LaterLink.as_str(), "later_link");
}

/// The same tree gives the same walk, whatever the threads: the same link
/// read, the same links listed, the same entries and bytes.
#[test]
fn p5_walk_19_the_link_read_is_the_same_on_every_run_at_every_thread_count() {
    let mut tree = linked_tree();
    // A second linked folder inside the first, also linked from outside it
    // nearer the root: its first link lies below the first folder's first.
    tree.file("a/1/2/3/data/g/f3", 300)
        .dir_link("d/g", "a/1/2/3/data/g");
    let first = link_walk(
        &tree,
        &WalkOptions {
            threads: 1,
            ..WalkOptions::default()
        },
    );
    let at = |path: &str| PathBuf::from(format!("/tm/{path}"));
    assert_eq!(
        first.skipped,
        [
            (at("b/data"), "later_link"),
            (at("c/data"), "later_link"),
            (at("d/g"), "later_link")
        ]
    );
    assert_eq!(first.bytes, 607);
    for threads in 1..=8 {
        for run in 0..50 {
            let walked = link_walk(
                &tree,
                &WalkOptions {
                    threads,
                    ..WalkOptions::default()
                },
            );
            assert_eq!(walked, first, "{threads} threads, run {run}");
        }
    }
}

/// A folder linked inside a linked folder: the inner one's links are met
/// only once the outer one is read, and its first link is still the one
/// read, below the outer folder's first link.
#[test]
fn p5_walk_19_a_linked_folder_inside_a_linked_folder_is_read_once() {
    let mut tree = MemProvider::new("/tm");
    tree.file("b1/x/inner/f", 10)
        .file("b1/x/other", 20)
        .dir_link("b2/x", "b1/x")
        .dir_link("b0/inner", "b1/x/inner")
        .dir_link("b3/inner", "b1/x/inner");
    for threads in [1, 4] {
        let walked = link_walk(
            &tree,
            &WalkOptions {
                threads,
                ..WalkOptions::default()
            },
        );
        let at = |path: &str| PathBuf::from(format!("/tm/{path}"));
        // b0/inner comes before b1/x/inner in the scan's order.
        assert_eq!(
            walked.skipped,
            [
                (at("b1/x/inner"), "later_link"),
                (at("b2/x"), "later_link"),
                (at("b3/inner"), "later_link")
            ],
            "{threads} threads"
        );
        assert!(walked.read.contains(&at("b0/inner")));
        assert!(walked.read.contains(&at("b1/x")));
        assert_eq!(walked.bytes, 30, "{threads} threads");
    }
}

/// A link the walk would not enter is never the one read: with the first
/// link excluded, the second is read and counted.
#[test]
fn p5_walk_19_an_excluded_first_link_leaves_the_folder_to_the_next() {
    let tree = linked_tree();
    let first = globset::GlobBuilder::new("a/1/2/3/data")
        .literal_separator(true)
        .build()
        .unwrap();
    let opts = WalkOptions {
        excludes: crate::glob::Set::new([&first], crate::glob::Limits::Shell).unwrap(),
        ..WalkOptions::default()
    };
    for threads in [1, 4] {
        let walked = link_walk(
            &tree,
            &WalkOptions {
                threads,
                ..opts.clone()
            },
        );
        let at = |path: &str| PathBuf::from(format!("/tm/{path}"));
        assert_eq!(
            walked.skipped,
            [
                (at("a/1/2/3/data"), "excluded"),
                (at("c/data"), "later_link")
            ],
            "{threads} threads"
        );
        assert!(walked.read.contains(&at("b/data")));
        assert!(
            walked
                .entries
                .iter()
                .any(|(path, ..)| path == &at("b/data/sub/f2"))
        );
        // The excluded link's bytes are those of a directory listed, the
        // folder's are counted under b/data.
        assert_eq!(
            walked
                .entries
                .iter()
                .filter(|(_, kind, _)| *kind == Kind::File)
                .map(|(.., size)| size)
                .sum::<u64>(),
            307
        );
    }
}

/// One Time Machine backup scanned alone: each of its folders has its
/// other link in another backup, outside the root, so each takes a round of
/// its own. A round costs what it decides, a few steps for its folder, not a
/// look at every link that still waits (n²/2 steps in all). The steps are
/// those `HardLinks::resolve` counts, its own loops over what it decides;
/// the time of the walk as a whole is
/// `p5_walk_19_a_lone_backup_walks_in_time_linear_in_its_folders`'s.
#[test]
fn p5_walk_19_each_round_costs_what_it_decides() {
    let n = 2_000;
    let mut tree = MemProvider::new("/tm");
    for i in 0..n {
        tree.file(format!("snap1/d{i:05}/f"), 10)
            .dir_link(format!("snap2/d{i:05}"), format!("snap1/d{i:05}"));
    }
    RESOLVE_STEPS.with(|steps| steps.set(0));
    let walked = link_walk_at(&tree, Path::new("/tm/snap2"), &WalkOptions::default());
    let steps = RESOLVE_STEPS.with(Cell::get);
    assert!(walked.skipped.is_empty());
    assert_eq!(walked.read.len(), n + 1);
    assert_eq!(walked.bytes, 10 * n as u64);
    assert!(steps <= 3 * n, "{steps} steps for {n} folders");
}

/// A lone backup's walk grows with its folders, not with their square:
/// in a release build 40,000 folders linked outside the root take about
/// ten times as long as 4,000, where a look at every waiting link in each
/// round, however cheap, makes it forty times or more. Timing, so ignored;
/// run it with `--release -- --ignored --nocapture`.
#[test]
#[ignore = "a timing; run in a release build by name"]
fn p5_walk_19_a_lone_backup_walks_in_time_linear_in_its_folders() {
    let time = |n: usize| {
        let mut tree = MemProvider::new("/tm");
        for i in 0..n {
            tree.file(format!("snap1/d{i:05}/f"), 10)
                .dir_link(format!("snap2/d{i:05}"), format!("snap1/d{i:05}"));
        }
        (0..3)
            .map(|_| {
                let started = std::time::Instant::now();
                let (result, events) =
                    walk_events(&tree, Path::new("/tm/snap2"), &WalkOptions::default());
                let took = started.elapsed();
                result.unwrap();
                let closed = events
                    .iter()
                    .filter(|event| matches!(event, ScanEvent::DirClosed { .. }))
                    .count();
                assert_eq!(closed, n + 1);
                took
            })
            .min()
            .unwrap()
    };
    let small = time(4_000);
    let large = time(40_000);
    let ratio = large.as_secs_f64() / small.as_secs_f64();
    eprintln!("a lone backup: 4,000 folders {small:?}, 40,000 {large:?}, {ratio:.1} times");
    assert!(
        ratio < 20.0,
        "40,000 folders take {ratio:.1} times as long as 4,000"
    );
}

/// Has `links` meet the link `path` (the names below the root, `/` between
/// them) of the folder with inode `ino` and `nlink` links, as directory
/// `id`: whether it is listed at once.
fn meet_at(links: &HardLinks, path: &str, ino: u64, nlink: u32, id: u32) -> bool {
    let mut names: Vec<&str> = path.split('/').collect();
    let name = names.pop().unwrap();
    let mut dir = Arc::new(DirHandle::detached("/tm", 0));
    for below in names {
        dir = Arc::new(DirHandle::below(dir, below));
    }
    let mut entry = MemProvider::new("/tm")
        .root(Path::new("/tm"), &WalkOptions::default())
        .unwrap();
    entry.name = NameRef::from(name);
    (entry.dev, entry.ino, entry.nlink) = (7, ino, nlink);
    entry.share = Share::Hardlink;
    let mut handle = DirHandle::below(Arc::clone(&dir), name);
    handle.id = DirId::new(id);
    links.meet(&dir, &entry, handle)
}

/// A round's links by id, each list in order: those read, those listed.
fn round_ids(round: Option<Round>) -> Option<(Vec<u32>, Vec<u32>)> {
    round.map(|round| {
        let mut entered: Vec<u32> = round.entered.iter().map(|dir| dir.id().get()).collect();
        let mut listed: Vec<u32> = round.listed.iter().map(|id| id.get()).collect();
        entered.sort_unstable();
        listed.sort_unstable();
        (entered, listed)
    })
}

/// A folder all of whose links waited is not decided once a link met since
/// gives it more links (one made after the others were listed): it waits
/// until the new ones are met too, and is read then through its first.
#[test]
fn p5_walk_19_a_folder_whose_link_count_rises_waits_for_its_new_links() {
    let links = HardLinks::new();
    // g, first in the order, has its other link elsewhere.
    assert!(!meet_at(&links, "a", 20, 2, 1));
    // f's two links wait, then a third says it has four.
    assert!(!meet_at(&links, "x/f", 10, 2, 2));
    assert!(!meet_at(&links, "y/f", 10, 2, 3));
    assert!(!meet_at(&links, "z/f", 10, 4, 4));
    // The round decides g alone.
    assert_eq!(round_ids(links.resolve()), Some((vec![1], vec![])));
    // h, then f's fourth link, the first of f's in the order: both decided.
    assert!(!meet_at(&links, "b", 30, 2, 5));
    assert!(!meet_at(&links, "c/f", 10, 4, 6));
    assert_eq!(
        round_ids(links.resolve()),
        Some((vec![5, 6], vec![2, 3, 4]))
    );
    assert!(links.resolve().is_none());
}

/// A round takes every link of the folders it decides out of those that
/// wait, so the next round's first link is a folder's not yet decided, and
/// the walk reads each folder whose link still waits.
#[test]
fn p5_walk_19_a_round_leaves_only_undecided_folders_waiting() {
    let links = HardLinks::new();
    // f's two links are a and c; g has one of its two at b.
    assert!(!meet_at(&links, "a", 10, 2, 1));
    assert!(!meet_at(&links, "b", 20, 2, 2));
    assert!(!meet_at(&links, "c", 10, 2, 3));
    assert_eq!(round_ids(links.resolve()), Some((vec![1], vec![3])));
    {
        let state = links.state.lock().unwrap();
        let waiting: Vec<(&[u8], DevIno)> = state
            .waiting
            .iter()
            .map(|(key, &ident)| (key.as_slice(), ident))
            .collect();
        assert_eq!(waiting, [(&b"b\0"[..], (7, 20))]);
        assert!(state.decided.contains(&(7, 10)));
        assert!(
            state
                .folders
                .keys()
                .all(|ident| !state.decided.contains(ident))
        );
    }
    assert_eq!(round_ids(links.resolve()), Some((vec![2], vec![])));
    assert!(links.resolve().is_none());
    // The same in a walk: r/a and r/c are one folder, and r/d has its other
    // link outside the root, so it is read in the round after.
    let mut tree = MemProvider::new("/tm");
    tree.file("r/a/f", 1)
        .dir_link("r/c", "r/a")
        .file("o/d/g", 2)
        .dir_link("r/d", "o/d");
    let at = |path: &str| PathBuf::from(format!("/tm/r/{path}"));
    for threads in [1, 4] {
        let opts = WalkOptions {
            threads,
            ..WalkOptions::default()
        };
        let walked = link_walk_at(&tree, Path::new("/tm/r"), &opts);
        assert_eq!(
            walked.skipped,
            [(at("c"), "later_link")],
            "{threads} threads"
        );
        assert_eq!(walked.read, [at(""), at("a"), at("d")], "{threads} threads");
        assert!(walked.entries.iter().any(|(path, ..)| path == &at("d/g")));
    }
}

/// Under `--follow-symlinks` a symbolic link to a folder with more than
/// one hard link is a way to it, not one of its links: the folder is not
/// taken to have all its links met while one lies unread, in a folder that
/// waits before them, and is read through its first link in the scan's
/// order, the symbolic link among them.
#[test]
fn p5_walk_19_a_followed_link_is_not_one_of_a_folders_hard_links() {
    let mut tree = MemProvider::new("/tm");
    // r/a has its other link outside the root: it waits until it is first.
    // r/a/x, inside it, has its other link at r/z/x, and r/m leads to it.
    tree.file("r/a/x/f", 10)
        .dir_link("r/z/x", "r/a/x")
        .dir_link("o/a", "r/a")
        .link("r/m", "a/x");
    let at = |path: &str| PathBuf::from(format!("/tm/r/{path}"));
    for threads in [1, 4, 8] {
        let opts = WalkOptions {
            threads,
            follow_symlinks: true,
            ..WalkOptions::default()
        };
        let walked = link_walk_at(&tree, Path::new("/tm/r"), &opts);
        assert_eq!(
            walked.skipped,
            [(at("m"), "later_link"), (at("z/x"), "later_link")],
            "{threads} threads"
        );
        assert!(walked.read.contains(&at("a/x")), "{threads} threads");
        assert!(walked.entries.iter().any(|(path, ..)| path == &at("a/x/f")));
    }
}

/// A directory whose links the platform does not report, or reports as
/// one, is read where it lies, as before: only a folder marked
/// `Share::Hardlink` with a link count above 1 waits.
#[test]
fn p5_walk_19_a_directory_with_one_link_changes_nothing() {
    let mut tree = MemProvider::new("/t");
    tree.file("a/f", 1).file("b/c/f", 2).dir("d");
    let walked = link_walk(&tree, &WalkOptions::default());
    assert!(walked.skipped.is_empty());
    let dirs: Vec<PathBuf> = ["/t", "/t/a", "/t/b", "/t/b/c", "/t/d"]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    assert_eq!(walked.read, dirs);
    // Every directory here reports 2 links (`st_nlink` on Linux), and none
    // is a link of another.
    let (_, events) = walk_events(&tree, tree.root_path(), &WalkOptions::default());
    assert!(events.iter().all(|event| !matches!(
        event,
        ScanEvent::Entry(entry) if entry.kind == Kind::Dir && (entry.nlink != 2 || entry.share != Share::None)
    )));
}

/// Reads `inner`, but cannot read the volume of `root`.
struct NoRootVolume<'a> {
    inner: &'a MemProvider,
    root: PathBuf,
}

impl Provider for NoRootVolume<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        if path == self.root {
            return Err(io::Error::from_raw_os_error(5));
        }
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

/// The warnings logged, each with the thread that logged it.
static LOGGED: Mutex<Vec<(ThreadId, String)>> = Mutex::new(Vec::new());

/// Keeps every warning logged in [`LOGGED`].
struct Recorder;

impl log::Log for Recorder {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            LOGGED
                .lock()
                .unwrap()
                .push((thread::current().id(), record.args().to_string()));
        }
    }

    fn flush(&self) {}
}

/// The warnings `work` logs on this thread: the recorder is installed for
/// the rest of the process the first time.
fn warnings_of(work: impl FnOnce()) -> Vec<String> {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        log::set_logger(&Recorder).unwrap();
        log::set_max_level(log::LevelFilter::Warn);
    });
    let here = thread::current().id();
    let taken = |logged: &mut Vec<(ThreadId, String)>| {
        let (mine, others) = std::mem::take(logged)
            .into_iter()
            .partition(|(thread, _)| *thread == here);
        *logged = others;
        mine.into_iter().map(|(_, line)| line).collect::<Vec<_>>()
    };
    taken(&mut LOGGED.lock().unwrap());
    work();
    taken(&mut LOGGED.lock().unwrap())
}

/// A root whose volume cannot be read: the walk records no volume for it,
/// which leaves the scan's `fs_type` null, says so on the log, naming the
/// root and the error, and delivers every other event as it would.
#[test]
fn p5_core_34_a_root_whose_volume_cannot_be_read_says_so() {
    let mut tree = MemProvider::new("/t");
    tree.file("a/f", 10).file("b", 20);
    let opts = WalkOptions::default();
    let failing = NoRootVolume {
        inner: &tree,
        root: PathBuf::from("/t"),
    };
    let mut walked = None;
    let logged = warnings_of(|| walked = Some(walk_events(&failing, Path::new("/t"), &opts)));
    let (summary, events) = walked.unwrap();
    summary.unwrap();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(
        logged[0].starts_with("cannot read the volume /t is on: ")
            && logged[0].contains("(os error 5)"),
        "{}",
        logged[0]
    );
    assert!(!events.iter().any(|e| matches!(e, ScanEvent::Volume(_))));
    // The same walk with the volume read: the one event more is its volume.
    // In any order the workers deliver them.
    let (_, read) = walk_events(&tree, Path::new("/t"), &opts);
    let sorted = |events: Vec<&ScanEvent>| {
        let mut shown: Vec<String> = events.iter().map(|e| format!("{e:?}")).collect();
        shown.sort();
        shown
    };
    let volumes = read
        .iter()
        .filter(|e| matches!(e, ScanEvent::Volume(_)))
        .count();
    assert_eq!(volumes, 1);
    assert_eq!(
        sorted(
            read.iter()
                .filter(|e| !matches!(e, ScanEvent::Volume(_)))
                .collect()
        ),
        sorted(events.iter().collect())
    );
}

/// What a walk reads of a mount at `point`, whose id in the mount table is 7.
fn read_at(point: &str, fs_type: &str, class: VolumeClass) -> VolumeInfo {
    let mut mount = MemProvider::new("/mem").volume(Path::new("/mem")).unwrap();
    (mount.mnt_id, mount.mount_point) = (7, point.into());
    (mount.fs_type, mount.class) = (fs_type.to_owned(), class);
    mount
}

/// What a mount was met as: its class, and whether the caller is to report
/// its volume.
fn as_met(met: &Met) -> (Option<VolumeClass>, bool) {
    (met.info.as_ref().map(|info| info.class), met.claim())
}

#[test]
fn p5_walk_21_two_mounts_on_one_id_in_turn_are_each_met_for_themselves() {
    let tmpfs = || Some(read_at("/mem/p/m1", "tmpfs", VolumeClass::Local));
    let bpf = || Some(read_at("/mem/q/m2", "bpf", VolumeClass::Kernel));
    let standing = || panic!("read though nothing changed");
    let mounts = MetMounts::default();
    let meet = |changes, read: &dyn Fn() -> Option<VolumeInfo>| {
        as_met(&mounts.meet(7, Some(changes), || (read(), true)))
    };
    assert_eq!(meet(1, &tmpfs), (Some(VolumeClass::Local), true));
    assert_eq!(meet(1, &standing), (Some(VolumeClass::Local), false));
    // The same mount, met again after another was mounted somewhere.
    assert_eq!(meet(2, &tmpfs), (Some(VolumeClass::Local), false));
    assert_eq!(meet(2, &standing), (Some(VolumeClass::Local), false));
    // Another mount on its id: of another type, at another point.
    assert_eq!(meet(3, &bpf), (Some(VolumeClass::Kernel), true));
    assert_eq!(meet(3, &standing), (Some(VolumeClass::Kernel), false));
    // A worker that read the first before the change and is late to say so
    // takes nothing from the second.
    assert_eq!(meet(2, &standing), (Some(VolumeClass::Local), false));
    assert_eq!(meet(3, &standing), (Some(VolumeClass::Kernel), false));
    // Each of the two differences tells mounts apart: a type at the same
    // point, and a point with the same type.
    let ramfs = || Some(read_at("/mem/q/m2", "ramfs", VolumeClass::Local));
    assert_eq!(meet(4, &ramfs), (Some(VolumeClass::Local), true));
    let other = || Some(read_at("/mem/r/m3", "ramfs", VolumeClass::Local));
    assert_eq!(meet(5, &other), (Some(VolumeClass::Local), true));
}

#[test]
fn p5_walk_21_a_mount_that_cannot_be_read_again_is_not_the_one_met_before() {
    let tmpfs = || Some(read_at("/mem/p/m1", "tmpfs", VolumeClass::Local));
    let mounts = MetMounts::default();
    assert!(mounts.meet(7, Some(1), || (tmpfs(), true)).claim());
    // Met as a mount no one could read: no class, and its volume, read as
    // the walk enters it, is reported unless it is one reported before.
    let unread = mounts.meet(7, Some(2), || (None, true));
    assert_eq!(as_met(&unread), (None, true));
    assert!(!mounts.claim_entered(7, &tmpfs().unwrap()));
    let ramfs = read_at("/mem/p/m1", "ramfs", VolumeClass::Local);
    assert!(mounts.claim_entered(7, &ramfs));
    assert!(!mounts.claim_entered(7, &ramfs));
    // It stands for the id until the next change, as one read does.
    let standing = mounts.meet(7, Some(2), || panic!("read though nothing changed"));
    assert_eq!(as_met(&standing), (None, false));
    // The one reported first still is.
    let again = mounts.meet(7, Some(3), || (tmpfs(), true));
    assert_eq!(as_met(&again), (Some(VolumeClass::Local), false));
    // What was read of another mount than the id's stands for nothing.
    for _ in 0..2 {
        let around = Some(read_at("/mem", "ext4", VolumeClass::Local));
        let met = mounts.meet(7, Some(4), || (around, false));
        assert_eq!(met.info.as_ref().unwrap().fs_type, "ext4");
    }
    let tmpfs = mounts.meet(7, Some(4), || (tmpfs(), true));
    assert_eq!(as_met(&tmpfs), (Some(VolumeClass::Local), false));
}

#[test]
fn p5_walk_21_mounts_are_read_each_time_where_nothing_marks_a_change() {
    // No mark to be had, or no id known: each is read each time it is met,
    // and told from the others by what was read.
    let (p, q) = ("/mem/p/m1", "/mem/q/m2");
    for id in [7, 0] {
        let (mounts, reads) = (MetMounts::default(), Cell::new(0));
        let meet = |point: &str| {
            let read = || {
                reads.set(reads.get() + 1);
                (Some(read_at(point, "tmpfs", VolumeClass::Local)), true)
            };
            as_met(&mounts.meet(id, None, read)).1
        };
        let first = [p, p, q, q, p].map(meet);
        assert_eq!(first, [true, false, true, false, false], "id {id}");
        assert_eq!(reads.get(), 5, "id {id}");
    }
}

/// A [`MemProvider`] whose folders `in` are all on the one mount of id 5, as
/// folders followed links lead to are; what is read of that mount first
/// fails.
struct ReadLate<'a> {
    inner: &'a MemProvider,
    failed: AtomicBool,
}

impl ReadLate<'_> {
    fn on(path: &Path, mut read: VolumeInfo) -> VolumeInfo {
        if path.iter().any(|name| name == "in") {
            read.mount_point = PathBuf::from("/elsewhere");
        }
        read
    }
}

impl Provider for ReadLate<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let start = out.len();
        self.inner.read_dir(dir, opts, out, errs)?;
        for entry in &mut out[start..] {
            if entry.name.as_bytes() == b"in" {
                entry.boundary = Boundary::Mount;
            }
            if entry.name.as_bytes() == b"in" || dir.mnt_id() == 5 {
                entry.mnt_id = 5;
            }
        }
        Ok(())
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        Ok(Self::on(path, self.inner.volume(path)?))
    }

    fn mount_info(&self, path: &Path, _dev: u64) -> io::Result<VolumeInfo> {
        if !self.failed.swap(true, Ordering::Relaxed) {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        self.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

#[test]
fn p5_walk_21_a_mount_first_read_as_the_walk_enters_it_is_reported_once() {
    // Met twice: it cannot be read the first time, so it is entered and its
    // volume read then; the second time it can be.
    let mut tree = MemProvider::new("/mem");
    tree.file("a/in/f", 1).file("b/in/g", 1);
    let provider = ReadLate {
        inner: &tree,
        failed: AtomicBool::new(false),
    };
    let opts = WalkOptions {
        threads: 1,
        ..WalkOptions::default()
    };
    let (result, events) = walk_events(&provider, tree.root_path(), &opts);
    result.unwrap();
    let (paths, _) = replay(tree.root_path(), &events);
    for path in ["/mem/a/in/f", "/mem/b/in/g"] {
        assert!(paths.contains(&PathBuf::from(path)), "{path}");
    }
    let volumes: Vec<(u64, PathBuf)> = events
        .iter()
        .filter_map(|e| match e {
            ScanEvent::Volume(v) => Some((v.mnt_id, v.mount_point.clone())),
            _ => None,
        })
        .collect();
    let root = tree.root_path().to_owned();
    assert_eq!(volumes, [(1, root), (5, PathBuf::from("/elsewhere"))]);
}

/// What a walk that follows links found: each entry and its kind, each
/// directory it listed without entering and why, each volume it reported
/// with its mount id and why it was not entered, all sorted, and what it
/// counted as excluded.
#[derive(Debug, PartialEq, Eq)]
struct Found {
    entries: Vec<(PathBuf, Kind)>,
    skipped: Vec<(PathBuf, Skip)>,
    volumes: Vec<(u64, Option<Skip>)>,
    excluded: u64,
}

impl Found {
    /// What a walk of `root` is to find, by paths below it: `entries` beside
    /// the root's own, and no volume but the root's.
    fn of(root: &Path, entries: &[(&str, Kind)], skipped: &[(&str, Skip)], excluded: u64) -> Found {
        let mut entries: Vec<(PathBuf, Kind)> = entries
            .iter()
            .map(|&(path, kind)| (root.join(path), kind))
            .collect();
        entries.push((root.to_owned(), Kind::Dir));
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Found {
            entries,
            skipped: skipped
                .iter()
                .map(|&(path, reason)| (root.join(path), reason))
                .collect(),
            volumes: vec![(1, None)],
            excluded,
        }
    }
}

/// Walks `root` with `opts` under `--follow-symlinks`, on `threads` workers.
fn follow_walk(provider: &impl Provider, root: &Path, threads: usize, opts: &WalkOptions) -> Found {
    let opts = WalkOptions {
        follow_symlinks: true,
        threads,
        ..opts.clone()
    };
    let (result, events) = walk_events(provider, root, &opts);
    let (_, dirs) = replay(root, &events);
    let mut entries = kinds(root, &events);
    let (mut skipped, mut volumes) = (Vec::new(), Vec::new());
    for event in &events {
        match event {
            ScanEvent::Skipped { dir, reason, .. } => skipped.push((dirs[dir].clone(), *reason)),
            ScanEvent::Volume(volume) => volumes.push((volume.mnt_id, volume.reason)),
            _ => {}
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    skipped.sort_by(|a, b| a.0.cmp(&b.0));
    volumes.sort_by_key(|volume| volume.0);
    Found {
        entries,
        skipped,
        volumes,
        excluded: result.unwrap().excluded,
    }
}

/// The two ways a scan leaves out the directories named `build`: the glob of
/// `--exclude build/` and a line of an ignore file, each with its name.
fn build_left_out() -> [(&'static str, WalkOptions); 2] {
    let build = globset::Glob::new("**/build").unwrap();
    let glob = WalkOptions {
        excludes: crate::glob::Set::new([&build], crate::glob::Limits::Shell).unwrap(),
        dirs_only: vec![true],
        ..WalkOptions::default()
    };
    let mut ignore = IgnoreRules::new();
    ignore.add(b"build/\n", "rules").unwrap();
    let ignore = WalkOptions {
        ignore,
        ..WalkOptions::default()
    };
    [("a glob", glob), ("an ignore rule", ignore)]
}

/// The cache rules of `names`, each confirmed by its marker.
fn cache_rules(names: &[(&str, &str)]) -> WalkOptions {
    let rule = |&(name, marker): &(&str, &str)| CacheRule {
        name: crate::glob::Matcher::new(
            globset::Glob::new(name).unwrap(),
            crate::glob::Limits::Shell,
        )
        .unwrap(),
        markers: vec![marker.into()],
    };
    WalkOptions {
        exclude_caches: names.iter().map(rule).collect(),
        ..WalkOptions::default()
    }
}

/// P5-WALK-18: a directory that an exclude leaves out at one link is read
/// through another, whichever the walk meets first, and the link left out
/// is listed and counted as left out either way.
#[test]
fn p5_walk_18_a_link_left_out_does_not_hide_its_directory() {
    let root = Path::new("/t/scan");
    let expected = Found::of(
        root,
        &[("b", Kind::Dir), ("b/f", Kind::File), ("build", Kind::Dir)],
        &[("build", Skip::Excluded)],
        1,
    );
    for (rule, opts) in build_left_out() {
        for names in [["build", "b"], ["b", "build"]] {
            let mut tree = MemProvider::new("/t");
            tree.file("lib/out/f", 10);
            for name in names {
                tree.link(format!("scan/{name}"), "../lib/out");
            }
            for threads in [1, 4] {
                let found = follow_walk(&tree, root, threads, &opts);
                assert_eq!(found, expected, "{rule}, {names:?}, {threads} threads");
            }
        }
    }
}

/// P5-WALK-18: so is one left out where it is listed below a followed link.
#[test]
fn p5_walk_18_a_directory_left_out_below_a_link_is_read_through_another() {
    let root = Path::new("/t/scan");
    let expected = Found::of(
        root,
        &[
            ("p", Kind::Dir),
            ("p/y", Kind::Dir),
            ("p/y/f", Kind::File),
            ("x", Kind::Dir),
            ("x/build", Kind::Dir),
        ],
        &[("x/build", Skip::Excluded)],
        1,
    );
    for (rule, opts) in build_left_out() {
        for deeper_first in [false, true] {
            let mut tree = MemProvider::new("/t");
            tree.file("lib/out/build/f", 10);
            if deeper_first {
                tree.link("scan/p/y", "../../lib/out/build");
            }
            tree.link("scan/x", "../lib/out")
                .link("scan/p/y", "../../lib/out/build");
            for threads in [1, 4] {
                let found = follow_walk(&tree, root, threads, &opts);
                let case = format!("{rule}, y first: {deeper_first}, {threads} threads");
                assert_eq!(found, expected, "{case}");
            }
        }
    }
}

/// P5-WALK-18: so is one that a cache rule leaves out by the link's name and
/// a marker beside it.
#[test]
fn p5_walk_18_a_link_taken_for_a_cache_does_not_hide_its_directory() {
    let root = Path::new("/t/scan");
    // `target` has a cache's name, for which the names beside it are kept,
    // and not its marker.
    let opts = cache_rules(&[("node_modules", "package.json"), ("target", "Cargo.toml")]);
    let expected = Found::of(
        root,
        &[
            ("a", Kind::Dir),
            ("a/f", Kind::File),
            ("node_modules", Kind::Dir),
            ("package.json", Kind::File),
            ("target", Kind::Dir),
            ("target/o", Kind::File),
        ],
        &[("node_modules", Skip::ExcludedCache)],
        1,
    );
    for names in [["node_modules", "a"], ["a", "node_modules"]] {
        let mut tree = MemProvider::new("/t");
        tree.file("lib/out/f", 10)
            .file("scan/package.json", 2)
            .file("scan/target/o", 10);
        for name in names {
            tree.link(format!("scan/{name}"), "../lib/out");
        }
        for threads in [1, 4] {
            let found = follow_walk(&tree, root, threads, &opts);
            assert_eq!(found, expected, "{names:?}, {threads} threads");
        }
    }
}

/// P5-WALK-18: a directory that holds a `CACHEDIR.TAG` is left out at every
/// link to it, not at the first alone.
#[test]
fn p5_walk_18_a_tagged_directory_is_left_out_at_every_link() {
    let root = Path::new("/t/scan");
    let mut tree = MemProvider::new("/t");
    tree.file("lib/out/f", 10)
        .cachedir_tag("lib/out")
        .link("scan/a", "../lib/out")
        .link("scan/b", "../lib/out");
    let expected = Found::of(
        root,
        &[("a", Kind::Dir), ("b", Kind::Dir)],
        &[("a", Skip::ExcludedCache), ("b", Skip::ExcludedCache)],
        2,
    );
    for threads in [1, 4] {
        let found = follow_walk(&tree, root, threads, &cache_rules(&[("never", "x")]));
        assert_eq!(found, expected, "{threads} threads");
    }
}

/// `/t/scan` with two links, `a` to `/t/bind`, where the directory
/// `/t/lib/out` is mounted a second time (mount 2), and `b` to that
/// directory by its own path, listed in the order of `names`.
fn bound_twice(names: [&str; 2]) -> MemProvider {
    let mut tree = MemProvider::new("/t");
    tree.file("lib/out/f", 10).file("bind/f", 10);
    for name in names {
        let target = if name == "a" { "../bind" } else { "../lib/out" };
        tree.link(format!("scan/{name}"), target);
    }
    tree
}

fn bound_provider(tree: &MemProvider) -> Mounted<'_> {
    let mounts = vec![
        row("/t", 1, VolumeClass::Local),
        row("/t/bind", 2, VolumeClass::Local),
    ];
    let mut provider = Mounted::new(tree, mounts);
    provider.bind_of = Some(("/t/bind", "/t/lib/out"));
    provider
}

/// P5-WALK-18: a directory that `-x` keeps the walk out of by one mount is
/// read by a link to its own path: the two paths share a device and inode.
#[test]
fn p5_walk_18_a_directory_kept_out_by_its_mount_is_read_by_its_own_path() {
    let root = Path::new("/t/scan");
    let x = WalkOptions {
        one_file_system: true,
        ..WalkOptions::default()
    };
    let read = [("b", Kind::Dir), ("b/f", Kind::File)];
    for threads in [1, 4] {
        // The mount first: listed, and not entered.
        let tree = bound_twice(["a", "b"]);
        let mut expected = Found::of(
            root,
            &[read[0], read[1], ("a", Kind::Dir)],
            &[("a", Skip::OneFileSystem)],
            0,
        );
        expected.volumes.push((2, Some(Skip::OneFileSystem)));
        let found = follow_walk(&bound_provider(&tree), root, threads, &x);
        assert_eq!(found, expected, "the mount first, {threads} threads");
        // The directory first: the second link to it stays a link.
        let tree = bound_twice(["b", "a"]);
        let expected = Found::of(root, &[read[0], read[1], ("a", Kind::Symlink)], &[], 0);
        let found = follow_walk(&bound_provider(&tree), root, threads, &x);
        assert_eq!(found, expected, "the directory first, {threads} threads");
    }
}

/// P5-WALK-18: a link to a directory the walk reads through another link
/// already asks nothing of the mount it leads to, and reports none.
#[test]
fn p5_walk_18_a_second_link_reports_no_mount_it_does_not_enter() {
    let root = Path::new("/t/scan");
    let tree = bound_twice(["b", "a"]);
    let expected = Found::of(
        root,
        &[("a", Kind::Symlink), ("b", Kind::Dir), ("b/f", Kind::File)],
        &[],
        0,
    );
    for threads in [1, 4] {
        let provider = bound_provider(&tree);
        let found = follow_walk(&provider, root, threads, &WalkOptions::default());
        assert_eq!(found, expected, "{threads} threads");
        assert!(provider.mount_info_calls.lock().unwrap().is_empty());
    }
}

/// P5-WALK-18: many links to one directory, met by 8 workers at once: one of
/// them is followed, and its file is listed once.
#[test]
fn p5_walk_18_links_met_at_once_read_their_directory_once() {
    let root = Path::new("/t/scan");
    let mut tree = MemProvider::new("/t");
    tree.file("lib/out/f", 10);
    for i in 0..64 {
        tree.link(format!("scan/d{i}/l"), "../../lib/out");
    }
    for round in 0..100 {
        let found = follow_walk(&tree, root, 8, &WalkOptions::default());
        let count = |kind| found.entries.iter().filter(|(_, k)| *k == kind).count();
        assert_eq!(
            (count(Kind::File), count(Kind::Symlink), count(Kind::Dir)),
            (1, 63, 1 + 64 + 1),
            "round {round}: {found:?}"
        );
    }
}

/// P5-WALK-18: two workers can both decide to enter one directory before
/// either has recorded it. Here the one that claimed the report of the mount
/// there is held, reading its volume, until the other has entered the
/// directory: it turns back, its link stays a link, and the row of the
/// volume, which the other left to it, still arrives.
#[test]
fn p5_walk_18_a_worker_overtaken_at_a_mount_still_reports_it() {
    let root = Path::new("/t/scan");
    let mut tree = MemProvider::new("/t");
    tree.file("mnt/f", 10)
        .link("scan/p/x", "../../mnt")
        .link("scan/q/y", "../../mnt");
    let mut provider = Mounted::new(
        &tree,
        vec![
            row("/t", 1, VolumeClass::Local),
            row("/t/mnt", 2, VolumeClass::Local),
        ],
    );
    provider.held_until_read = Some("/t/mnt");
    let found = follow_walk(&provider, root, 2, &WalkOptions::default());
    assert!(
        provider.overtaken.load(Ordering::Relaxed),
        "no worker entered the mount while the other decided: {found:?}"
    );
    let count = |kind| found.entries.iter().filter(|(_, k)| *k == kind).count();
    assert_eq!(
        (count(Kind::File), count(Kind::Symlink), count(Kind::Dir)),
        (1, 1, 1 + 2 + 1),
        "{found:?}"
    );
    let reads = provider.reads.lock().unwrap();
    let of_it = reads.iter().filter(|read| *read == Path::new("/t/mnt"));
    assert_eq!(of_it.count(), 1, "{reads:?}");
    assert_eq!(found.volumes, [(1, None), (2, None)]);
    assert!(found.skipped.is_empty(), "{found:?}");
}
