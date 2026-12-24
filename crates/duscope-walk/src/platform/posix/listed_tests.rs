//! P5-SEC-12: the walk reads only the directories it listed. A directory is
//! opened by its name below its parent's descriptor while the walk keeps
//! that, and otherwise by the names below the nearest directory it holds;
//! either way it is read only when its device and inode are the ones its
//! parent's listing gave. The tests that change the keep limit, which is the
//! process's, run in child processes ([`p5_sec_12_child_process`]), one for
//! each route an open of more than one name takes ([`ROUTES`]).

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::io;
use std::os::fd::{AsFd as _, AsRawFd as _, FromRawFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use duscope_testkit::TestEnv;

use super::{
    KEEP_LIMIT, KEPT_PEAK, list_names, open_at, open_dir, open_handle, raise_nofile_limit, reopen,
};
use crate::{
    DirHandle, DirId, Entry, Flush, Kind, NameRef, Provider, STAT_BATCH, ScanError, ScanEvent,
    VolumeInfo, WalkOptions, walk_with,
};

/// The case the child process runs, the directory it runs it in, and the
/// route it opens more than one name by.
const CASE: &str = "DUSCOPE_TEST_LISTED_CASE";
const DIR: &str = "DUSCOPE_TEST_LISTED_DIR";
const ROUTE: &str = "DUSCOPE_TEST_LISTED_ROUTE";

/// The routes of an open of more than one name ([`super::open_no_links`]):
/// the kernel's open that refuses a link in any component (macOS's
/// `O_NOFOLLOW_ANY`, Linux's `openat2`), and each name on its own with
/// `O_NOFOLLOW`, where there is no such open. The second is taken under the
/// test switch [`super::NO_LINK_OPEN_REFUSED`], which stands for a seccomp
/// profile that answers `openat2` with `EPERM` (the answer the switch makes
/// the call give), a Linux before 5.6 (`ENOSYS`, the same route) and a
/// macOS that ignores `O_NOFOLLOW_ANY`.
const ROUTES: [&str; 2] = ["kernel", "one-name-at-a-time"];

/// Runs `case` of [`p5_sec_12_child_process`] in a child process for each
/// of [`ROUTES`], each in a directory of `env`'s.
fn in_child(env: &TestEnv, case: &str) {
    let child = "platform::posix::listed_tests::p5_sec_12_child_process";
    for route in ROUTES {
        let dir = env.tmp_dir().join(format!("{case}-{route}"));
        std::fs::create_dir(&dir).unwrap();
        let out = env
            .command(std::env::current_exe().unwrap())
            .args(["--exact", child, "--ignored", "--test-threads", "1"])
            .args(["--nocapture"])
            .env(CASE, case)
            .env(DIR, &dir)
            .env(ROUTE, route)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{route}: {stdout}{stderr}");
        assert!(
            stdout.contains("1 passed"),
            "{route}: the child did not run: {stdout}"
        );
    }
}

#[test]
#[ignore = "run in a child process by the p5_sec_12 tests that set the keep limit"]
fn p5_sec_12_child_process() {
    // `--ignored` runs reach it without its parent.
    let (Ok(case), Some(dir)) = (
        std::env::var(CASE),
        std::env::var_os(DIR).map(PathBuf::from),
    ) else {
        return;
    };
    // The keep limit is set once per process, at the first walk's setup;
    // set after it, it holds.
    raise_nofile_limit();
    let one_name_at_a_time = match std::env::var(ROUTE).as_deref() {
        Ok("kernel") => false,
        Ok("one-name-at-a-time") => true,
        other => panic!("no route {other:?}"),
    };
    super::NO_LINK_OPEN_REFUSED.store(one_name_at_a_time, Ordering::Relaxed);
    eprintln!(
        "{case}, opening more than one name: {:?}",
        std::env::var(ROUTE)
    );
    match case.as_str() {
        "escape" => escape(&dir),
        "ancestor" => ancestor(&dir),
        "deep" => deep(&dir),
        "links" => links(&dir, one_name_at_a_time),
        "linked-root" => linked_root(&dir),
        "followed" => followed(&dir),
        "followed-swapped" => followed_swapped(&dir),
        "search-only" => search_only(&dir),
        other => panic!("no case {other}"),
    }
}

/// The platform's provider and the fallback, each walked in turn.
fn providers() -> Vec<(&'static str, Box<dyn Provider>)> {
    vec![
        ("native", crate::platform::native().unwrap()),
        ("fallback", crate::platform::fallback().unwrap()),
    ]
}

/// Wraps a provider; once the directory named `trigger` has been read, or
/// with no trigger once a link has been followed (its path resolved and the
/// entry there read), renames `victim` aside and puts a symbolic link to
/// `outside` at its name, or with `moved` the directory `outside` itself: a
/// directory replaced between its listing and the reads below it.
struct Swapper<'a> {
    inner: &'a dyn Provider,
    trigger: Option<&'static [u8]>,
    victim: PathBuf,
    outside: PathBuf,
    moved: bool,
}

impl Swapper<'_> {
    fn swap(&self) {
        let aside = self.victim.with_file_name("aside");
        if aside.symlink_metadata().is_ok() {
            return;
        }
        std::fs::rename(&self.victim, &aside).unwrap();
        if self.moved {
            std::fs::rename(&self.outside, &self.victim).unwrap();
        } else {
            std::os::unix::fs::symlink(&self.outside, &self.victim).unwrap();
        }
    }

    fn swap_after(&self, dir: &DirHandle) {
        if self.trigger == Some(dir.name().as_bytes()) {
            self.swap();
        }
    }
}

impl Provider for Swapper<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let read = self.inner.read_dir(dir, opts, out, errs);
        self.swap_after(dir);
        read
    }

    fn read_dir_split(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
    ) -> io::Result<()> {
        let read = self.inner.read_dir_split(dir, opts, out, errs, later);
        self.swap_after(dir);
        read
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
        let read = self
            .inner
            .read_dir_streaming(dir, opts, out, errs, later, flush);
        self.swap_after(dir);
        read
    }

    fn stat_names(
        &self,
        dir: &DirHandle,
        names: &[NameRef],
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.inner.stat_names(dir, names, opts, out, errs)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn mount_info(&self, path: &Path, dev: u64) -> io::Result<VolumeInfo> {
        self.inner.mount_info(path, dev)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }

    fn follow(&self, path: &Path, opts: &WalkOptions) -> io::Result<(PathBuf, Entry)> {
        let followed = self.inner.follow(path, opts);
        if self.trigger.is_none() {
            self.swap();
        }
        followed
    }
}

/// What a walk delivered.
#[derive(Debug, Default)]
struct Seen {
    /// Every entry, by name, with its apparent size.
    entries: Vec<(Vec<u8>, u64)>,
    /// What the walk did not read, by name, with the error number: a
    /// directory closed with an error or vanished (`ENOENT`), an entry with
    /// an error or vanished.
    not_read: BTreeMap<Vec<u8>, i32>,
    /// The summary's directories that could not be read and entries with
    /// an error (the envelope's `error_count`), and its vanished entries
    /// (`vanished_count`).
    errors: u64,
    vanished: u64,
}

impl Seen {
    fn count(&self, name: &[u8]) -> usize {
        self.entries.iter().filter(|(n, _)| n == name).count()
    }

    /// The entries in name order, to compare two walks by.
    fn sorted(&self) -> Vec<(Vec<u8>, u64)> {
        let mut entries = self.entries.clone();
        entries.sort();
        entries
    }
}

fn walk_seen(provider: &dyn Provider, root: &Path) -> Seen {
    let opts = WalkOptions {
        threads: 1,
        ..WalkOptions::default()
    };
    walk_seen_with(provider, root, &opts)
}

fn walk_seen_with(provider: &dyn Provider, root: &Path, opts: &WalkOptions) -> Seen {
    let mut dirs: BTreeMap<DirId, Vec<u8>> = BTreeMap::new();
    let mut seen = Seen::default();
    let summary = walk_with(provider, root, opts, |event| match event {
        ScanEvent::Entry(entry) => {
            if let Some(id) = entry.dir {
                dirs.insert(id, entry.name.as_bytes().to_vec());
            }
            seen.entries
                .push((entry.name.as_bytes().to_vec(), entry.apparent));
        }
        ScanEvent::Error(error) => {
            seen.not_read
                .insert(error.name.as_bytes().to_vec(), error.errno);
        }
        ScanEvent::Vanished { dir, name } => {
            let name = name.map_or_else(|| dirs[&dir].clone(), |name| name.as_bytes().to_vec());
            seen.not_read.insert(name, libc::ENOENT);
        }
        ScanEvent::DirClosed {
            dir,
            errno: Some(errno),
        } => {
            seen.not_read.insert(dirs[&dir].clone(), errno);
        }
        _ => {}
    })
    .unwrap();
    (seen.errors, seen.vanished) = (
        summary.unreadable_dirs + summary.entry_errors,
        summary.vanished,
    );
    seen
}

#[test]
fn p5_sec_12_a_directory_swapped_for_a_link_after_its_listing_is_never_read_through_it() {
    in_child(&TestEnv::new(), "escape");
}

/// root/P/dNNNN/f, and outside/dNNNN/SECRET; once P is read, it is renamed
/// aside and a link to outside put at its name. With its descriptor kept,
/// P's directories are opened below it and read; with none kept (a walk
/// whose kept descriptors are full), they are opened by the names below the
/// root, and never read through the link: the open refuses it, by either
/// route, and the walk records each as vanished, as the tree changed since
/// its listing (no error: `error_count` unchanged).
fn escape(dir: &Path) {
    let names = ["d0000", "d0001", "d0002"];
    for (label, provider) in providers() {
        for keep in [1024, 0] {
            let at = dir.join(format!("{label}-{keep}"));
            let (root, outside) = (at.join("root"), at.join("outside"));
            for name in names {
                std::fs::create_dir_all(root.join("P").join(name)).unwrap();
                std::fs::write(root.join("P").join(name).join("f"), b"x").unwrap();
                std::fs::create_dir_all(outside.join(name)).unwrap();
                std::fs::write(outside.join(name).join("SECRET"), b"y").unwrap();
            }
            let swapper = Swapper {
                inner: &*provider,
                trigger: Some(b"P"),
                victim: root.join("P"),
                outside,
                moved: false,
            };
            KEEP_LIMIT.store(keep, Ordering::Relaxed);
            let seen = walk_seen(&swapper, &root);
            eprintln!("{label} keep {keep}: {seen:?}");
            assert_eq!(
                seen.count(b"SECRET"),
                0,
                "{label} keep {keep}: read outside the root"
            );
            if keep == 0 {
                assert_eq!(seen.count(b"f"), 0, "{label}: read through the link");
                // The link on the way refused by the open: vanished, on both
                // systems and by either route.
                for name in names {
                    let errno = seen.not_read.get(name.as_bytes());
                    assert_eq!(errno, Some(&libc::ENOENT), "{label}: {name}");
                }
                assert_eq!((seen.errors, seen.vanished), (0, 3), "{label}");
            } else {
                assert_eq!(seen.count(b"f"), names.len(), "{label}: P's own");
                assert!(seen.not_read.is_empty(), "{label}: {:?}", seen.not_read);
            }
        }
    }
}

#[test]
fn p5_sec_12_stat_batches_never_follow_a_swapped_ancestor() {
    in_child(&TestEnv::new(), "ancestor");
}

/// root/A/P holding 2,000 one-byte files, and outside/P holding files of
/// the same names, of 100,000 bytes each (sparse); once P is read, A is
/// renamed aside and a link to outside put at its name. P's names past the
/// first 1,024 are read in stat batches, which open P again: below its
/// descriptor when the walk keeps it, which reads the listed P; when not, by
/// the names below the root, which never reach outside/P: the open refuses
/// the link, and each name is vanished. The platform's provider on macOS
/// reads P whole, with no stat batch.
fn ancestor(dir: &Path) {
    const N: usize = 2000;
    const BIG: u64 = 100_000;
    for (label, provider) in providers() {
        for keep in [1024, 0] {
            let at = dir.join(format!("{label}-{keep}"));
            let (root, outside) = (at.join("root"), at.join("outside"));
            std::fs::create_dir_all(root.join("A/P")).unwrap();
            std::fs::create_dir_all(outside.join("P")).unwrap();
            for i in 0..N {
                let name = format!("n{i:04}");
                std::fs::write(root.join("A/P").join(&name), b"x").unwrap();
                std::fs::File::create(outside.join("P").join(&name))
                    .unwrap()
                    .set_len(BIG)
                    .unwrap();
            }
            let swapper = Swapper {
                inner: &*provider,
                trigger: Some(b"P"),
                victim: root.join("A"),
                outside,
                moved: false,
            };
            KEEP_LIMIT.store(keep, Ordering::Relaxed);
            let seen = walk_seen(&swapper, &root);
            let files = |size: u64| {
                seen.entries
                    .iter()
                    .filter(|(name, apparent)| name.starts_with(b"n") && *apparent == size)
                    .count()
            };
            let (own, big) = (files(1), files(BIG));
            let not_read = seen.not_read.keys().filter(|n| n.starts_with(b"n")).count();
            eprintln!("{label} keep {keep}: own {own}, outside {big}, not read {not_read}");
            assert_eq!(big, 0, "{label} keep {keep}: read outside the root");
            assert_eq!(own + not_read, N, "{label} keep {keep}");
            if keep == 0 && (label == "fallback" || cfg!(target_os = "linux")) {
                assert_eq!(
                    own, STAT_BATCH,
                    "{label}: the first batch, read when listed"
                );
                assert_eq!(seen.errors, 0, "{label}");
                assert!(
                    seen.not_read.values().all(|&e| e == libc::ENOENT),
                    "{label}: {:?}",
                    seen.not_read
                        .values()
                        .collect::<std::collections::BTreeSet<_>>()
                );
            } else if keep != 0 {
                assert_eq!(own, N, "{label}: the listed P, read through its descriptor");
            }
        }
    }
}

#[test]
fn p5_sec_12_a_tree_deeper_than_path_max_is_read_whole_past_the_keep_limit() {
    in_child(&TestEnv::new(), "deep");
}

/// A comb deeper than `PATH_MAX`: a spine of 200-byte names, each level
/// holding a directory `t` with a file `f`, a file `x`, and the next level;
/// a file `bottom` at the end. Walked with every descriptor kept, two, and
/// none but the root's, the walk reads it whole each time: a directory
/// whose parent's descriptor is not kept is opened by the names below the
/// nearest one that is, in pieces shorter than `PATH_MAX`.
fn deep(dir: &Path) {
    let root = dir.join("deep");
    std::fs::create_dir(&root).unwrap();
    let spine = [b'd'; 200]
        .iter()
        .chain(b"\0")
        .copied()
        .collect::<Vec<u8>>();
    let spine = CStr::from_bytes_with_nul(&spine).unwrap();
    let levels = usize::try_from(libc::PATH_MAX).unwrap() / 200 + 4;
    let create = |dir: &OwnedFd, name: &CStr| {
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC;
        // SAFETY: `dir` is open and `name` is NUL-terminated; the mode is
        // the variadic argument O_CREAT reads.
        let file = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o644) };
        assert!(file >= 0, "{}", io::Error::last_os_error());
        // SAFETY: `file` was just opened and is owned by nothing else.
        drop(unsafe { OwnedFd::from_raw_fd(file) });
    };
    let mkdir = |dir: &OwnedFd, name: &CStr| {
        // SAFETY: `dir` is open and `name` is NUL-terminated.
        assert_eq!(
            unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) },
            0,
            "{}",
            io::Error::last_os_error()
        );
        open_at(Some(dir.as_fd()), name).unwrap()
    };
    let mut at = open_dir(&root).unwrap();
    for _ in 0..levels {
        let tooth = mkdir(&at, c"t");
        create(&tooth, c"f");
        create(&at, c"x");
        at = mkdir(&at, spine);
    }
    create(&at, c"bottom");
    drop(at);
    // The root, each level's spine, `t`, `f` and `x`, and `bottom`.
    let expected = 1 + 4 * levels + 1;
    for (label, provider) in providers() {
        for keep in [1024, 2, 0] {
            KEEP_LIMIT.store(keep, Ordering::Relaxed);
            let seen = walk_seen(&*provider, &root);
            assert!(
                seen.not_read.is_empty(),
                "{label} keep {keep}: {:?}",
                seen.not_read
                    .iter()
                    .map(|(name, errno)| (
                        String::from_utf8_lossy(&name[..name.len().min(8)]),
                        errno
                    ))
                    .collect::<Vec<_>>()
            );
            assert_eq!(seen.entries.len(), expected, "{label} keep {keep}");
            assert_eq!(seen.count(b"bottom"), 1, "{label} keep {keep}");
        }
    }
    // The test environment removes its directory by path, which cannot
    // reach the bottom of the comb.
    remove_below(&open_dir(dir).unwrap(), c"deep");
}

/// Removes the directory `name` of the directory open on `dir`, and all it
/// holds, through descriptors: a path to its bottom may be longer than
/// `PATH_MAX`.
fn remove_below(dir: &OwnedFd, name: &CStr) {
    let fd = open_at(Some(dir.as_fd()), name).unwrap();
    for entry in list_names(fd.as_fd()).unwrap() {
        let entry = std::ffi::CString::new(entry.as_bytes()).unwrap();
        // SAFETY: `fd` is open and `entry` is NUL-terminated.
        if unsafe { libc::unlinkat(fd.as_raw_fd(), entry.as_ptr(), 0) } != 0 {
            remove_below(&fd, &entry);
        }
    }
    drop(fd);
    // SAFETY: `dir` is open and `name` is NUL-terminated.
    let removed = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
    assert_eq!(removed, 0, "{}", io::Error::last_os_error());
}

#[test]
fn p5_sec_12_a_root_reached_through_a_link_is_read_whole_at_any_keep_limit() {
    in_child(&TestEnv::new(), "linked-root");
}

/// A tree given by a path through a symbolic link: `link`, a link to it;
/// `via/tree`, through a link to its parent; and on macOS the path under
/// `/var` or `/tmp`, which are links into `/private`. Each is walked as
/// given where its last name is a directory, and held as a scan from a
/// shell holds its root: resolved, then opened from `/` one name at a time
/// ([`crate::CheckedDir::hold`]). With every descriptor kept, two, and none
/// but the root's, each walk reads what a walk of the resolved path with
/// every descriptor kept reads, with no error and nothing vanished. With
/// none kept, every directory below the root's own is opened by the names
/// below the root's descriptor, held for the whole walk: no open starts
/// from the root's path, so none goes through the link it was given by.
fn linked_root(dir: &Path) {
    let top = dir.join("top");
    let tree = top.join("tree");
    comb(&tree, 6);
    std::os::unix::fs::symlink(&tree, dir.join("link")).unwrap();
    std::os::unix::fs::symlink(&top, dir.join("via")).unwrap();
    let real = tree.canonicalize().unwrap();
    let mut given = vec![dir.join("link"), dir.join("via/tree")];
    if cfg!(target_os = "macos") {
        let short = real
            .strip_prefix("/private")
            .expect("a directory under /private");
        given.push(Path::new("/").join(short));
    }
    for (label, provider) in providers() {
        KEEP_LIMIT.store(1024, Ordering::Relaxed);
        let whole = walk_seen(&*provider, &real);
        assert!(whole.not_read.is_empty(), "{label}: {:?}", whole.not_read);
        assert_eq!(whole.count(b"f"), 6, "{label}");
        for path in &given {
            assert_eq!(path.canonicalize().unwrap(), real);
            // A walk takes a root whose last name is a link as the link
            // itself; a scan resolves it first.
            let as_given = !path.symlink_metadata().unwrap().is_symlink();
            for keep in [1024, 2, 0] {
                for held in [false, true] {
                    if !held && !as_given {
                        continue;
                    }
                    KEEP_LIMIT.store(keep, Ordering::Relaxed);
                    KEPT_PEAK.store(0, Ordering::Relaxed);
                    let opts = WalkOptions {
                        threads: 1,
                        held_root: held.then(|| Arc::new(hold(&real))),
                        ..WalkOptions::default()
                    };
                    let root = if held { &real } else { path };
                    let seen = walk_seen_with(&*provider, root, &opts);
                    let at = format!("{label} {} keep {keep} held {held}", path.display());
                    assert!(seen.not_read.is_empty(), "{at}: {:?}", seen.not_read);
                    assert_eq!((seen.errors, seen.vanished), (0, 0), "{at}");
                    assert_eq!(seen.sorted(), whole.sorted(), "{at}");
                    assert!(KEPT_PEAK.load(Ordering::Relaxed) <= keep, "{at}");
                }
            }
        }
    }
}

/// `path`, resolved, held open as a scan from a shell holds its root.
fn hold(path: &Path) -> crate::HeldRoot {
    let parent = crate::CheckedDir::open(path.parent().unwrap()).unwrap();
    parent.hold(path.file_name().unwrap()).unwrap()
}

/// `levels` directories one inside another below `root`, `L0` down, each
/// holding a file `f` of as many bytes as its depth and a directory `s`
/// with a file `g`.
fn comb(root: &Path, levels: usize) {
    let mut at = root.to_path_buf();
    for level in 0..levels {
        at.push(format!("L{level}"));
        std::fs::create_dir_all(at.join("s")).unwrap();
        std::fs::write(at.join("f"), vec![b'x'; level + 1]).unwrap();
        std::fs::write(at.join("s/g"), b"g").unwrap();
    }
}

/// Under the fallback provider a held root is read as that provider reads
/// a root and the entries it lists: on Linux with the mount table's kind of
/// mount id (from 6.8 the kernel also gives one no other mount is given),
/// on macOS with `stat`'s device (on the System volume the volume group's,
/// not the volume's own). A root whose id is of another kind than its
/// entries' takes each directory it lists for a mount: a second volume row,
/// and under `-x` nothing below the root entered.
#[test]
fn p5_sec_12_under_the_fallback_provider_a_held_root_has_the_mount_id_its_entries_have() {
    let env = TestEnv::new();
    let top = env.tmp_dir().join("held");
    comb(&top, 3);
    let top = top.canonicalize().unwrap();
    let opts = WalkOptions {
        threads: 1,
        fallback: true,
        one_file_system: true,
        ..WalkOptions::default()
    };
    let provider = crate::provider(&opts).unwrap();
    let mut roots = vec![top.clone(), top.join("L0/f")];
    if cfg!(target_os = "macos") {
        // On the System volume, whose own device is not `stat`'s.
        roots.push(PathBuf::from("/usr"));
    }
    for root in &roots {
        let held = crate::platform::held_entry(&hold(root), &opts).unwrap();
        let unheld = provider.root(root, &opts).unwrap();
        assert_eq!(
            (held.dev, held.mnt_id),
            (unheld.dev, unheld.mnt_id),
            "{}",
            root.display()
        );
    }
    let opts = WalkOptions {
        held_root: Some(Arc::new(hold(&top))),
        ..opts
    };
    let (mut files, mut volumes) = (0, 0);
    let summary = walk_with(&*provider, &top, &opts, |event| match event {
        ScanEvent::Entry(entry) if entry.kind == Kind::File => files += 1,
        ScanEvent::Volume(_) => volumes += 1,
        _ => {}
    })
    .unwrap();
    assert_eq!(
        (files, volumes, summary.vanished),
        (6, 1, 0),
        "files, volume rows and vanished of a held root's walk under -x"
    );
}

#[test]
fn p5_sec_12_a_link_followed_mid_tree_is_read_whole_at_any_keep_limit() {
    in_child(&TestEnv::new(), "followed");
}

/// `root/a/b/link`, a link to `target`, a comb outside the root, walked
/// under `--follow-symlinks` with every descriptor kept, two, and none but
/// the root's: each walk reads what the first does, the comb once, with no
/// error and nothing vanished. A directory reached through a followed link
/// is opened by the path the link resolved to when it was followed, with
/// no link followed on the way, and read only if it is the directory found
/// there then. Below it, a directory whose parent's descriptor is not kept
/// is opened by the names below the nearest kept descriptor at or below the
/// followed directory, or where none is, below the followed directory
/// opened again by that path: never through the link.
fn followed(dir: &Path) {
    let (root, target) = (dir.join("root"), dir.join("target"));
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::write(root.join("a/b/own"), b"own").unwrap();
    comb(&target, 6);
    std::os::unix::fs::symlink(&target, root.join("a/b/link")).unwrap();
    let opts = WalkOptions {
        threads: 1,
        follow_symlinks: true,
        ..WalkOptions::default()
    };
    for (label, provider) in providers() {
        let mut first: Option<Seen> = None;
        for keep in [1024, 2, 0] {
            KEEP_LIMIT.store(keep, Ordering::Relaxed);
            KEPT_PEAK.store(0, Ordering::Relaxed);
            let seen = walk_seen_with(&*provider, &root, &opts);
            let at = format!("{label} keep {keep}");
            assert!(seen.not_read.is_empty(), "{at}: {:?}", seen.not_read);
            assert_eq!((seen.errors, seen.vanished), (0, 0), "{at}");
            assert_eq!(seen.count(b"f"), 6, "{at}: the comb, once");
            assert_eq!(seen.count(b"link"), 1, "{at}");
            assert!(KEPT_PEAK.load(Ordering::Relaxed) <= keep, "{at}");
            match &first {
                None => first = Some(seen),
                Some(first) => assert_eq!(seen.sorted(), first.sorted(), "{at}"),
            }
        }
    }
}

#[test]
fn p5_sec_12_a_followed_link_below_a_search_only_directory_is_read() {
    in_child(&TestEnv::new(), "search-only");
}

/// Under `--follow-symlinks`, `root/link`, a link to a directory whose
/// resolved path passes through `gate`, a directory that may be searched
/// but not listed (mode 0311): a lookup by path needs search permission
/// only, and so does the walk's open of the resolved path, by either route:
/// the directory and the one below it are read, nothing vanished. Root
/// passes any mode, so the case says nothing there.
fn search_only(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    if crate::platform::effective_uid() == 0 {
        eprintln!("skipped: root passes any mode");
        return;
    }
    let dir = dir.canonicalize().unwrap();
    let (root, gate) = (dir.join("root"), dir.join("gate"));
    let target = gate.join("pub/target");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(target.join("sub")).unwrap();
    std::fs::write(target.join("data"), b"1").unwrap();
    std::fs::write(target.join("sub/data"), b"2").unwrap();
    std::os::unix::fs::symlink(&target, root.join("link")).unwrap();
    let opts = WalkOptions {
        threads: 1,
        follow_symlinks: true,
        ..WalkOptions::default()
    };
    std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o311)).unwrap();
    let seen: Vec<_> = providers()
        .into_iter()
        .map(|(label, provider)| (label, walk_seen_with(&*provider, &root, &opts)))
        .collect();
    std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (label, seen) in seen {
        assert!(seen.not_read.is_empty(), "{label}: {:?}", seen.not_read);
        assert_eq!((seen.errors, seen.vanished), (0, 0), "{label}");
        assert_eq!(seen.count(b"data"), 2, "{label}");
    }
}

#[test]
fn p5_sec_12_a_followed_link_is_read_only_as_the_directory_it_led_to() {
    in_child(&TestEnv::new(), "followed-swapped");
}

/// As [`followed`], but once the walk has followed the link (resolved its
/// path and read the entry there), the directory it led to is renamed
/// aside, and `outside`, holding `SECRET`, is put at its path, or a link to
/// `outside`. With every descriptor kept and none, the walk reads neither:
/// the open of the resolved path refuses the link, or opens a directory
/// that is not the one found there, and the followed directory is
/// vanished, with no error.
fn followed_swapped(dir: &Path) {
    let opts = WalkOptions {
        threads: 1,
        follow_symlinks: true,
        ..WalkOptions::default()
    };
    for (label, provider) in providers() {
        for moved in [true, false] {
            for keep in [1024, 0] {
                let at = dir.join(format!("{label}-{moved}-{keep}"));
                let (root, target) = (at.join("root"), at.join("target"));
                let outside = at.join("outside");
                std::fs::create_dir_all(root.join("a/b")).unwrap();
                comb(&target, 3);
                std::fs::create_dir(&outside).unwrap();
                std::fs::write(outside.join("SECRET"), b"y").unwrap();
                std::os::unix::fs::symlink(&target, root.join("a/b/link")).unwrap();
                let swapper = Swapper {
                    inner: &*provider,
                    trigger: None,
                    victim: target,
                    outside,
                    moved,
                };
                KEEP_LIMIT.store(keep, Ordering::Relaxed);
                let seen = walk_seen_with(&swapper, &root, &opts);
                let at = format!("{label} moved {moved} keep {keep}");
                assert_eq!(
                    seen.count(b"SECRET"),
                    0,
                    "{at}: read where the link did not lead"
                );
                assert_eq!(seen.count(b"f"), 0, "{at}");
                assert_eq!(seen.not_read.get(&b"link"[..]), Some(&libc::ENOENT), "{at}");
                assert_eq!((seen.errors, seen.vanished), (0, 1), "{at}");
            }
        }
    }
}

#[test]
fn p5_sec_12_a_directory_replaced_after_its_listing_is_not_opened() {
    // The handle of `listed`, as its parent's listing read it; then another
    // directory, and then a link to the first, put at its name. Neither is
    // read: by its name below the parent, by the path of a stat batch's
    // reopen, or as a checked walk's child.
    let env = TestEnv::new();
    let base = env.tmp_dir().canonicalize().unwrap();
    let listed = base.join("listed");
    std::fs::create_dir(&listed).unwrap();
    let handle = DirHandle::detached(&listed, 1);
    let parent = DirHandle::detached(&base, 0);
    let entry = crate::platform::fallback()
        .unwrap()
        .root(&listed, &WalkOptions::default())
        .unwrap();
    open_handle(&handle).unwrap();
    let handle = DirHandle::detached(&listed, 1);

    std::fs::rename(&listed, base.join("aside")).unwrap();
    std::fs::create_dir(&listed).unwrap();
    for error in [
        open_handle(&handle).unwrap_err(),
        reopen(&handle).unwrap_err(),
        super::open_child(&parent, &entry, false).unwrap_err(),
    ] {
        assert_eq!(error.raw_os_error(), Some(libc::ENOENT), "{error}");
    }

    // A link: refused by the open's `O_NOFOLLOW` (`ENOTDIR` with
    // `O_DIRECTORY`, on Linux and macOS), and vanished as well.
    std::fs::remove_dir(&listed).unwrap();
    std::os::unix::fs::symlink(base.join("aside"), &listed).unwrap();
    for error in [
        open_handle(&handle).unwrap_err(),
        reopen(&handle).unwrap_err(),
        super::open_child(&parent, &entry, false).unwrap_err(),
    ] {
        assert_eq!(error.raw_os_error(), Some(libc::ENOENT), "{error}");
    }
}

#[test]
fn p5_sec_12_an_open_of_more_than_one_name_follows_no_link_on_the_way() {
    // By each route ([`ROUTES`]), one child process each: the kernel's open
    // that refuses a link in any component, and one name at a time, taken
    // under the test switch `NO_LINK_OPEN_REFUSED`. The switch is what a
    // seccomp profile that answers `openat2` with `EPERM` does to the walk
    // (it makes the call answer so), what a Linux before 5.6 does
    // (`ENOSYS`, the same route), and what a macOS that ignores
    // `O_NOFOLLOW_ANY` does.
    in_child(&TestEnv::new(), "links");
}

/// `via`, a link to `real`: `via/sub` opened by [`super::open_no_links`],
/// relative to a directory and from `/`, is refused; `real/sub` opens, the
/// same directory either way. The refusal is `ELOOP` from the kernel's
/// open, and `ENOTDIR` opening one name at a time, as Linux and macOS both
/// answer `O_DIRECTORY` with `O_NOFOLLOW` on a link; the walk records
/// either as the directory vanished ([`super::changed`]). With
/// `one_name_at_a_time`, Linux has stopped asking for `openat2`, and macOS
/// has no flag.
fn links(dir: &Path, one_name_at_a_time: bool) {
    let base = dir.canonicalize().unwrap();
    std::fs::create_dir_all(base.join("real/sub")).unwrap();
    std::os::unix::fs::symlink(base.join("real"), base.join("via")).unwrap();
    let start = open_dir(&base).unwrap();
    let absolute = |name: &str| base.join(name).into_os_string().into_encoded_bytes();
    let real = super::open_no_links(Some(start.as_fd()), b"real/sub").unwrap();
    let from_root = super::open_no_links(None, &absolute("real/sub")).unwrap();
    assert_eq!(ident(&real), ident(&from_root));
    let refused = if one_name_at_a_time {
        libc::ENOTDIR
    } else {
        libc::ELOOP
    };
    for error in [
        super::open_no_links(Some(start.as_fd()), b"via/sub").unwrap_err(),
        super::open_no_links(None, &absolute("via/sub")).unwrap_err(),
    ] {
        assert_eq!(error.raw_os_error(), Some(refused), "{error}");
        let changed = super::changed(error).raw_os_error();
        assert_eq!(changed, Some(libc::ENOENT), "recorded vanished");
    }
    if one_name_at_a_time {
        #[cfg(target_os = "linux")]
        assert!(super::super::linux::openat2::unavailable(), "openat2 asked");
        #[cfg(target_os = "macos")]
        assert_eq!(super::no_link_flag(), None, "O_NOFOLLOW_ANY used");
    }
}

/// The device and inode of the directory open on `fd`.
fn ident(fd: &OwnedFd) -> (u64, u64) {
    super::unlink::fd_ident(fd.as_fd()).unwrap()
}

#[test]
fn p5_sec_12_every_directory_near_the_root_passes_its_identity_check() {
    // The directories of `/` and of each of them, as the platform's provider
    // lists them, open as the directories listed: on macOS the firmlinks
    // into the Data volume and `/dev`, and the volumes mounted at
    // `/System/Volumes` (the Data volume's root among them), listed as a
    // walk rooted at `/System` lists them; on Linux the kernel's
    // filesystems. One this process may not read may fail; none may differ
    // from its listing (`ENOENT`) and still be there.
    let provider = crate::platform::native().unwrap();
    let opts = WalkOptions {
        threads: 1,
        ..WalkOptions::default()
    };
    let root = Arc::new(DirHandle::detached("/", 0));
    let mut opened = 0;
    let mut level = vec![root];
    #[cfg(target_os = "macos")]
    let mut volumes = 0;
    for depth in 0..2 {
        // The level below `/` also holds `/System/Volumes`, whose
        // directories are listed with the rest.
        #[cfg(target_os = "macos")]
        if depth == 1 {
            level.push(Arc::new(DirHandle::detached("/System/Volumes", 1)));
        }
        let mut next = Vec::new();
        for dir in level {
            let (mut out, mut errs, mut later) = (Vec::new(), Vec::new(), Vec::new());
            if provider
                .read_dir_split(&dir, &opts, &mut out, &mut errs, &mut later)
                .is_err()
            {
                continue;
            }
            for entry in out.iter().filter(|entry| entry.kind == Kind::Dir) {
                if provider.untriggered_automount(entry) {
                    continue;
                }
                let child = DirHandle::new(
                    DirId::new(1),
                    None,
                    entry,
                    Some(Arc::clone(&dir)),
                    dir.kept_fd(),
                );
                match open_handle(&child) {
                    Ok(_) => {
                        opened += 1;
                        #[cfg(target_os = "macos")]
                        if dir.path() == Path::new("/System/Volumes") {
                            volumes += 1;
                        }
                        if depth == 0 {
                            next.push(Arc::new(child));
                        }
                    }
                    Err(e) if matches!(e.raw_os_error(), Some(libc::EACCES | libc::EPERM)) => {}
                    // Gone since it was listed: a process's directory in
                    // `/proc`, a temporary one.
                    Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                        assert!(
                            std::fs::symlink_metadata(child.path()).is_err(),
                            "{}: the directory listed, still there, is not opened as itself",
                            child.path().display()
                        );
                    }
                    Err(e) => panic!("{}: {e}", child.path().display()),
                }
            }
        }
        level = next;
    }
    assert!(opened > 10, "{opened} directories opened");
    #[cfg(target_os = "macos")]
    if Path::new("/System/Volumes/Data").is_dir() {
        assert!(volumes >= 2, "{volumes} volumes opened at /System/Volumes");
    }
}

#[test]
fn p5_sec_12_a_listed_name_that_is_not_one_component_is_never_an_entry() {
    // The names `readdir` gives the walk (the fallback provider's, and the
    // macOS provider's where a bulk read is refused): a name that is not one
    // path component never reaches the walk, and is warned of and counted as
    // an entry that could not be read, with no name. `.` and `..`, which
    // every listing gives, are dropped before (`each_name`).
    let env = TestEnv::new();
    let dir = DirHandle::detached(env.tmp_dir(), 0);
    let (mut given, mut refused) = (Vec::new(), Vec::new());
    for name in [&b".."[..], b"a/b", b"/etc", b"", b"a\0b", b"plain"] {
        super::walk_name(
            &dir,
            NameRef::new(name),
            &mut |name| given.push(name),
            &mut refused,
        );
    }
    assert_eq!(given, [NameRef::new(b"plain")]);
    assert_eq!(refused.len(), 5);
    for error in &refused {
        assert_eq!((error.name.as_bytes(), error.errno), (&b""[..], crate::EIO));
    }
    for name in [&b".."[..], b"a/b", b"/etc", b"", b"a\0b"] {
        assert!(
            crate::names::tests::was_refused(name),
            "{}",
            name.escape_ascii()
        );
    }
}

/// The Data volume's root, `/System/Volumes/Data`, where a walk rooted at
/// `/System` or `/System/Volumes` enters it by its mount point. Its listing
/// (`FSOPT_RETURN_REALDEV`) gives the Data volume's own device and inode 2;
/// `fstat` of the directory opened gives the inode the kernel makes up for
/// the second root of a volume group, as the two share one `st_dev`. The
/// tree has not changed, so it opens as the directory listed. Nothing in
/// the volume is read.
#[cfg(target_os = "macos")]
mod data_volume {
    use std::path::Path;
    use std::sync::Arc;

    use super::super::{open_handle, raise_nofile_limit, reopen};
    use crate::{
        DirHandle, DirId, Entry, Kind, Provider, ScanError, ScanEvent, Skip, VolumeInfo,
        WalkOptions, walk_with,
    };

    const DATA: &str = "/System/Volumes/Data";

    /// Whether this Mac has the Data volume mounted there.
    fn here() -> bool {
        Path::new(DATA).is_dir()
    }

    #[test]
    fn p5_sec_12_macos_the_data_volumes_mount_point_opens_as_the_directory_listed() {
        if !here() {
            duscope_testkit::skip("no /System/Volumes/Data here");
            return;
        }
        raise_nofile_limit();
        let provider = crate::platform::native().unwrap();
        let opts = WalkOptions::default();
        // `/System/Volumes`, one level below a root of `/System`.
        let parent = Arc::new(DirHandle::detached("/System/Volumes", 1));
        let (mut out, mut errs) = (Vec::new(), Vec::new());
        provider
            .read_dir(&parent, &opts, &mut out, &mut errs)
            .unwrap();
        let data = out
            .iter()
            .find(|e| e.name.as_bytes() == b"Data")
            .expect("Data is listed in /System/Volumes");
        assert_eq!(data.kind, Kind::Dir);
        // The walk enters it from this root.
        assert_eq!(provider.skip(&parent, data, &opts), None, "entered");
        // By its name below its parent's descriptor, and by the names below
        // the nearest directory held (its parent's not kept).
        for (route, parent_fd) in [("by name", parent.kept_fd()), ("unkept", None)] {
            let handle = DirHandle::new(
                DirId::new(7),
                None,
                data,
                Some(Arc::clone(&parent)),
                parent_fd,
            );
            let opened = open_handle(&handle).map(|_| ());
            assert!(opened.is_ok(), "{route}: {opened:?} (listed {data:?})");
        }
    }

    #[test]
    fn p5_sec_12_macos_a_root_at_the_data_volumes_mount_point_opens_again_for_a_stat_batch() {
        if !here() {
            duscope_testkit::skip("no /System/Volumes/Data here");
            return;
        }
        raise_nofile_limit();
        let provider = crate::platform::native().unwrap();
        let opts = WalkOptions::default();
        let data = Path::new(DATA);
        // Not held, as a library walk of that root.
        let entry = provider.root(data, &opts).unwrap();
        let root = DirHandle::new(DirId::ROOT, Some(data.to_owned()), &entry, None, None);
        let unheld = open_handle(&root).map(|_| ());
        // Held, as a scan from a shell holds it, and opened again through
        // that descriptor for a stat batch.
        let parent = crate::CheckedDir::open(Path::new("/System/Volumes")).unwrap();
        let held = Arc::new(parent.hold(std::ffi::OsStr::new("Data")).unwrap());
        let entry = crate::platform::held_entry(&held, &opts).unwrap();
        let mut root = DirHandle::new(DirId::ROOT, Some(data.to_owned()), &entry, None, None);
        root.checked = true;
        root.keep_fd(held.dir_fd().unwrap());
        let first = open_handle(&root).map(|_| ());
        let again = reopen(&root).map(|_| ());
        assert!(
            unheld.is_ok() && first.is_ok() && again.is_ok(),
            "not held {unheld:?}; held {first:?}, a stat batch's open {again:?}"
        );
    }

    /// A provider that lists the walk's root with the platform's provider
    /// and opens every other directory as the walk does, listing it empty:
    /// the walk's own decisions and records for the directories one level
    /// down, with nothing read in them.
    struct OneLevel<'a> {
        inner: &'a dyn Provider,
    }

    impl Provider for OneLevel<'_> {
        fn read_dir(
            &self,
            dir: &DirHandle,
            opts: &WalkOptions,
            out: &mut Vec<Entry>,
            errs: &mut Vec<ScanError>,
        ) -> std::io::Result<()> {
            if dir.id() == DirId::ROOT {
                self.inner.read_dir(dir, opts, out, errs)
            } else {
                open_handle(dir).map(|_| ())
            }
        }

        fn skip(&self, dir: &DirHandle, entry: &Entry, opts: &WalkOptions) -> Option<Skip> {
            self.inner.skip(dir, entry, opts)
        }

        fn volume(&self, path: &Path) -> std::io::Result<VolumeInfo> {
            self.inner.volume(path)
        }

        fn mount_info(&self, path: &Path, dev: u64) -> std::io::Result<VolumeInfo> {
            self.inner.mount_info(path, dev)
        }

        fn root(&self, path: &Path, opts: &WalkOptions) -> std::io::Result<Entry> {
            self.inner.root(path, opts)
        }
    }

    #[test]
    fn p5_sec_12_macos_a_walk_that_enters_the_data_volume_by_its_mount_point_reads_it() {
        if !here() {
            duscope_testkit::skip("no /System/Volumes/Data here");
            return;
        }
        raise_nofile_limit();
        let native = crate::platform::native().unwrap();
        let provider = OneLevel { inner: &*native };
        let root = Path::new("/System/Volumes");
        for held in [true, false] {
            let opts = WalkOptions {
                threads: 1,
                held_root: held.then(|| {
                    let parent = crate::CheckedDir::open(Path::new("/System")).unwrap();
                    Arc::new(parent.hold(std::ffi::OsStr::new("Volumes")).unwrap())
                }),
                ..WalkOptions::default()
            };
            let mut names = std::collections::BTreeMap::new();
            let (mut vanished, mut volumes) = (Vec::new(), Vec::new());
            let summary = walk_with(&provider, root, &opts, |event| match event {
                ScanEvent::Entry(entry) => {
                    if let Some(id) = entry.dir {
                        names.insert(id, entry.name.as_bytes().to_vec());
                    }
                }
                ScanEvent::Volume(volume) => volumes.push(volume.mount_point.clone()),
                ScanEvent::Vanished { dir, name: None } => vanished.push(names[&dir].clone()),
                _ => {}
            })
            .unwrap();
            assert!(
                !vanished.iter().any(|name| name == b"Data"),
                "held {held}: the Data volume recorded vanished ({} in all)",
                summary.vanished
            );
            assert!(
                volumes.iter().any(|point| point == Path::new(DATA)),
                "held {held}: no row for the Data volume: {volumes:?}"
            );
        }
    }
}
