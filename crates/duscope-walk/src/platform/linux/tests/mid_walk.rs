//! P5-WALK-13: a filesystem mounted during the walk, below a directory the
//! walk has not listed yet, is a mount the walk crosses into, whether its
//! entries take their mount ids from `statx` or from the mount table read
//! at the walk's start: the platform provider, the same with `statx`
//! answering as Linux 5.4 to 5.7 does, and the fallback provider. These
//! tests mount a tmpfs: root, and `DUSCOPE_TEST_PLATFORM=1`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once};

use duscope_testkit::TestEnv;

use super::super::LinuxProvider;
use super::super::mounts::{TABLE_READS, parse_mountinfo};
use super::super::statx::{Kernel, answer_as};
use crate::platform::posix;
use crate::{
    CheckedDir, DirHandle, DirId, Entry, Flags, Flush, HeldRoot, NameRef, Provider, ScanError,
    ScanEvent, Skip, VolumeClass, VolumeInfo, WalkOptions, WalkSummary, walk_with,
};

/// Whether the test runs here: with `DUSCOPE_TEST_PLATFORM=1`, as root;
/// says why not otherwise (`duscope_testkit::skip`, which fails in CI).
fn as_root() -> bool {
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return false;
    }
    if posix::system::effective_uid() != 0 {
        duscope_testkit::skip("mounting needs root");
        return false;
    }
    true
}

/// Runs `program` with `args` in the test's environment, failing the test
/// when it fails.
fn run(env: &TestEnv, program: &str, args: &[&OsStr]) {
    let out = env.command(program).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Unmounts its point when dropped, if anything is mounted there: lazily
/// where `umount` finds it busy.
struct Unmount<'a>(&'a TestEnv, PathBuf);

impl Drop for Unmount<'_> {
    fn drop(&mut self) {
        let umount = |lazy: bool| {
            let mut cmd = self.0.command("umount");
            if lazy {
                cmd.arg("-l");
            }
            cmd.arg(&self.1).output().is_ok_and(|o| o.status.success())
        };
        if !umount(false) && mounted(&self.1) {
            let _ = umount(true);
        }
    }
}

/// Whether something is mounted at `point`, by this process's mount table.
fn mounted(point: &Path) -> bool {
    super::super::mounts::parse_mountinfo(&fs::read("/proc/self/mountinfo").unwrap())
        .iter()
        .any(|m| m.path == point)
}

/// Wraps a provider. Just before the walk reads the directory `before`, it
/// mounts a tmpfs on `at` holding `from-tmpfs` and `tdir/inner`, as
/// something else on the machine might: after the walk has begun and read
/// the mount table, and before the listing that meets `at`.
struct MountBefore<'a> {
    inner: &'a dyn Provider,
    env: &'a TestEnv,
    before: PathBuf,
    at: PathBuf,
    once: Once,
}

impl MountBefore<'_> {
    fn mount_before(&self, dir: &DirHandle) {
        if dir.path() != self.before {
            return;
        }
        self.once.call_once(|| {
            run(
                self.env,
                "mount",
                &[
                    "-t".as_ref(),
                    "tmpfs".as_ref(),
                    "-o".as_ref(),
                    "size=1m".as_ref(),
                    "tmpfs".as_ref(),
                    self.at.as_os_str(),
                ],
            );
            fs::write(self.at.join("from-tmpfs"), b"x").unwrap();
            fs::create_dir(self.at.join("tdir")).unwrap();
            fs::write(self.at.join("tdir/inner"), b"y").unwrap();
        });
    }
}

impl Provider for MountBefore<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.mount_before(dir);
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
        self.mount_before(dir);
        self.inner.read_dir_split(dir, opts, out, errs, later)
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
        self.mount_before(dir);
        self.inner
            .read_dir_streaming(dir, opts, out, errs, later, flush)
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

    fn times_listing(&self) -> bool {
        self.inner.times_listing()
    }

    fn skip(&self, dir: &DirHandle, entry: &Entry, opts: &WalkOptions) -> Option<Skip> {
        self.inner.skip(dir, entry, opts)
    }

    fn untriggered_automount(&self, entry: &Entry) -> bool {
        self.inner.untriggered_automount(entry)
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

    fn default_threads(&self) -> usize {
        self.inner.default_threads()
    }
}

/// What a walk read and reported.
struct Seen {
    entries: BTreeMap<PathBuf, Entry>,
    volumes: Vec<VolumeInfo>,
    skipped: BTreeMap<PathBuf, Skip>,
    summary: WalkSummary,
}

impl Seen {
    /// The volume rows, as `mount point:type:reason`, for a failure's
    /// message.
    fn rows(&self) -> Vec<String> {
        self.volumes
            .iter()
            .map(|v| format!("{}:{}:{:?}", v.mount_point.display(), v.fs_type, v.reason))
            .collect()
    }
}

fn walk(provider: &dyn Provider, root: &Path, opts: &WalkOptions) -> Seen {
    let mut dirs: BTreeMap<DirId, PathBuf> = BTreeMap::new();
    let (mut entries, mut volumes, mut skipped) = (BTreeMap::new(), Vec::new(), BTreeMap::new());
    let summary = walk_with(provider, root, opts, |event| match event {
        ScanEvent::Entry(entry) => {
            let path = if entry.dir == Some(DirId::ROOT) {
                root.to_owned()
            } else {
                dirs[&entry.parent].join(entry.name.as_os_str())
            };
            if let Some(id) = entry.dir {
                dirs.insert(id, path.clone());
            }
            entries.insert(path, entry);
        }
        ScanEvent::Volume(volume) => volumes.push(volume),
        ScanEvent::Skipped { dir, reason, .. } => {
            skipped.insert(dirs[&dir].clone(), reason);
        }
        _ => {}
    })
    .unwrap();
    Seen {
        entries,
        volumes,
        skipped,
        summary,
    }
}

/// The hold a scan from a shell takes on `root` ([`WalkOptions::held_root`]).
fn hold(root: &Path) -> Arc<HeldRoot> {
    let parent = CheckedDir::open(root.parent().unwrap()).unwrap();
    Arc::new(parent.hold(root.file_name().unwrap()).unwrap())
}

/// Asserts that the walk took the directory `at`, on the tmpfs mounted on
/// `t` during the walk, for that mount: not on the mount of `outside`, the
/// directory it was listed in, and no subvolume; under -x left out, with
/// the tmpfs's row, else entered, with its row; and what the mount hides
/// never read.
fn crossed(
    seen: &Seen,
    (at, outside, t): (&Path, &Path, &Path),
    one_file_system: bool,
    case: &str,
) {
    let (entry, around) = (&seen.entries[at], &seen.entries[outside]);
    assert_ne!(entry.mnt_id, around.mnt_id, "{case}: {entry:?}");
    assert!(!entry.flags.contains(Flags::SUBVOLUME), "{case}: {entry:?}");
    let row = seen
        .volumes
        .iter()
        .find(|v| v.mount_point == t)
        .unwrap_or_else(|| panic!("{case}: no row for the tmpfs: {:?}", seen.rows()));
    assert_eq!(
        (row.fs_type.as_str(), row.class, row.reason),
        (
            "tmpfs",
            VolumeClass::Memory,
            one_file_system.then_some(Skip::OneFileSystem)
        ),
        "{case}"
    );
    let read = |name: &str| seen.entries.contains_key(&at.join(name));
    if one_file_system {
        assert_eq!(seen.skipped.get(at), Some(&Skip::OneFileSystem), "{case}");
        assert!(
            !seen.entries.keys().any(|p| p.starts_with(at) && p != at),
            "{case}: read below the mount"
        );
    } else {
        assert_eq!(seen.skipped.get(at), None, "{case}");
        assert!(read("from-tmpfs") && read("tdir/inner"), "{case}");
    }
    assert!(!read("own") && !read("sub/deep"), "{case}");
    assert_eq!(seen.summary.vanished, 0, "{case}");
}

#[test]
#[ignore = "mounts a tmpfs as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_13_linux_a_mount_made_before_its_parent_is_listed_is_a_crossing() {
    // root/{a/f, b/t/own, b/t/sub/deep, l -> b/t}. A tmpfs is mounted on
    // `b/t` once the walk has begun: listed, when `b` is about to be read,
    // so that `b`'s listing meets `t` as the tmpfs's root; followed, under
    // --follow-symlinks, when the root is, so that the link `l` leads to it.
    // Each provider, from a shell's held root and without one, takes `t`,
    // and `l`, for the mount it is: left out under -x with its volume row,
    // else entered with its row, never flagged a subvolume.
    let env = TestEnv::new();
    if !as_root() {
        return;
    }
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("mid-walk");
    let (b, t, l) = (root.join("b"), root.join("b/t"), root.join("l"));
    fs::create_dir_all(root.join("a")).unwrap();
    fs::write(root.join("a/f"), b"a").unwrap();
    fs::create_dir_all(t.join("sub")).unwrap();
    fs::write(t.join("own"), b"own").unwrap();
    fs::write(t.join("sub/deep"), b"deep").unwrap();
    std::os::unix::fs::symlink("b/t", &l).unwrap();
    let providers = ["native", "native, statx as 5.4 to 5.7", "fallback"];
    for (how, before, at, outside) in [("listed", &b, &t, &b), ("followed", &root, &l, &root)] {
        for provider in providers {
            for one_file_system in [false, true] {
                for held in [false, true] {
                    let case = format!("{how}, {provider}, -x {one_file_system}, held {held}");
                    let inner: Box<dyn Provider> = match provider {
                        "native" => Box::new(LinuxProvider::new()),
                        "fallback" => crate::platform::fallback().unwrap(),
                        _ => Box::new(LinuxProvider::before_5_8()),
                    };
                    let mounting = MountBefore {
                        inner: &*inner,
                        env: &env,
                        before: before.clone(),
                        at: t.clone(),
                        once: Once::new(),
                    };
                    // A held root's entry is read by the walk's own `statx`,
                    // which the emulation does not reach. Asked for the
                    // reusable mount id alone, as for the fallback provider,
                    // it has the table's, as on Linux 5.4 to 5.7, where it
                    // takes its volume's from the table: the kind of id the
                    // entries get.
                    let opts = WalkOptions {
                        one_file_system,
                        follow_symlinks: how == "followed",
                        fallback: provider != "native",
                        threads: 1,
                        held_root: held.then(|| hold(&root)),
                        ..WalkOptions::default()
                    };
                    let unmount = Unmount(&env, t.clone());
                    let seen = walk(&mounting, &root, &opts);
                    drop(unmount);
                    assert!(mounting.once.is_completed(), "{case}: nothing was mounted");
                    crossed(&seen, (at, outside, &t), one_file_system, &case);
                    assert!(seen.entries.contains_key(&root.join("a/f")), "{case}");
                }
            }
        }
    }
}

/// A step of the walk at one directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The walk is about to read it.
    Reads,
    /// The walk has read it, and looks at nothing it listed yet.
    Listed,
    /// The mount on it was just read by its path, and the walk has done
    /// nothing with the answer yet.
    MountRead,
}

/// Wraps a provider for the tests of P5-WALK-21 and calls `change` at each
/// [`Step`] of the walk. Its `statx` answers as `kernel`'s does, in the walk's
/// workers too. What it leaves to the trait's defaults reads a directory
/// whole, through [`Provider::read_dir`].
struct Changing<'a> {
    inner: &'a dyn Provider,
    kernel: Kernel,
    change: &'a (dyn Fn(&Path, Step) + Sync),
}

impl Provider for Changing<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let path = dir.path();
        (self.change)(&path, Step::Reads);
        let read = self.inner.read_dir(dir, opts, out, errs);
        (self.change)(&path, Step::Listed);
        read
    }

    fn untriggered_automount(&self, entry: &Entry) -> bool {
        self.inner.untriggered_automount(entry)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn mount_info(&self, path: &Path, dev: u64) -> io::Result<VolumeInfo> {
        let read = self.inner.mount_info(path, dev);
        (self.change)(path, Step::MountRead);
        read
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }

    /// A worker ends with the walk, so the band holds on it to the end.
    fn worker_started(&self) {
        std::mem::forget(answer_as(self.kernel));
    }
}

/// Where a test's child process mounts, in its environment.
const DIR: &str = "P5_WALK_21_DIR";

/// Runs `test`, the whole of the test `name` of this file, as root in a child
/// process with a mount namespace of its own, with a directory to mount
/// below: no mount made here shows in another test's namespace, and no other
/// test's reads of the mount table are counted here.
fn in_its_own_namespace(name: &str, test: impl Fn(&TestEnv, &Path)) {
    let env = TestEnv::new();
    if let Some(dir) = std::env::var_os(DIR) {
        return test(&env, Path::new(&dir));
    }
    if !as_root() {
        return;
    }
    let out = env
        .command("unshare")
        .args(["--mount", "--propagation", "private"])
        .arg(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(format!("platform::linux::tests::mid_walk::{name}"))
        .args(["--ignored", "--nocapture"])
        .env(DIR, fs::canonicalize(env.tmp_dir()).unwrap())
        .output()
        .unwrap();
    let printed = [out.stdout, out.stderr].map(|o| String::from_utf8_lossy(&o).into_owned());
    assert!(out.status.success(), "{}{}", printed[0], printed[1]);
    assert!(
        printed[0].contains("1 passed"),
        "no child ran: {}",
        printed[0]
    );
    eprint!("{}", printed[1]);
}

/// The providers of these tests: the platform's as the running kernel
/// answers it, and as Linux 5.10 to 6.7 does, whose mount ids are the mount
/// table's; and the fallback one, which takes its ids from the table.
const HOW: [(&str, Kernel); 3] = [
    ("native", Kernel::Running),
    ("native, statx as 5.10 to 6.7", Kernel::Before6_8),
    ("fallback", Kernel::Running),
];

/// The id the system's mount table gives what is mounted on `point`.
fn table_id(point: &Path) -> Option<u64> {
    parse_mountinfo(&fs::read("/proc/self/mountinfo").unwrap())
        .iter()
        .rfind(|m| m.path == point)
        .map(|m| m.id)
}

/// Mounts a filesystem of type `fs_type`, with a folder `below` in it, on
/// `at`.
fn mount(env: &TestEnv, fs_type: &str, at: &Path) {
    let args = ["-t", fs_type, fs_type].map(OsStr::new);
    run(env, "mount", &[&args[..], &[at.as_ref()]].concat());
    fs::create_dir(at.join("below")).unwrap();
}

/// A mount taken away during a walk, and the one made then: each its type
/// and its point.
struct Change<'a> {
    old: (&'a str, &'a Path),
    new: (&'a str, &'a Path),
    at: (&'a Path, Step),
}

/// Walks `root` while `change` happens, the new mount made on the id of the
/// old one. The kernel hands an id on as soon as its mount is gone, so the
/// new mount has it, unless another mount made on the machine took it in
/// between: then all of it is done again.
fn walk_through(
    env: &TestEnv,
    root: &Path,
    (how, kernel): (&str, Kernel),
    held: bool,
    change: &Change<'_>,
) -> Seen {
    let (old, new) = (change.old.1, change.new.1);
    for _ in 0..50 {
        let _unmount = [old, new].map(|point| Unmount(env, point.to_owned()));
        mount(env, change.old.0, old);
        let id = table_id(old).unwrap();
        let (once, given) = (Once::new(), AtomicU64::new(0));
        let swap = |dir: &Path, step: Step| {
            if (dir, step) == change.at {
                once.call_once(|| {
                    run(env, "umount", &[old.as_ref()]);
                    mount(env, change.new.0, new);
                    given.store(table_id(new).unwrap(), Ordering::Relaxed);
                });
            }
        };
        let _band = answer_as(kernel);
        let inner: Box<dyn Provider> = if how == "fallback" {
            crate::platform::fallback().unwrap()
        } else {
            Box::new(LinuxProvider::new())
        };
        let changing = Changing {
            inner: &*inner,
            kernel,
            change: &swap,
        };
        let opts = WalkOptions {
            fallback: how == "fallback",
            threads: 1,
            held_root: held.then(|| hold(root)),
            ..WalkOptions::default()
        };
        let seen = walk(&changing, root, &opts);
        assert!(once.is_completed(), "{how}: nothing was mounted");
        if given.into_inner() == id {
            return seen;
        }
    }
    panic!("{how}: no mount was given the id of the one before");
}

/// The types and reasons of the volume rows of a mount at `point`.
fn rows_at<'s>(seen: &'s Seen, point: &Path) -> Vec<(&'s str, Option<Skip>)> {
    let at = seen.volumes.iter().filter(|v| v.mount_point == point);
    at.map(|v| (v.fs_type.as_str(), v.reason)).collect()
}

/// Asserts that the walk took the mount at `point` for one of type
/// `fs_type`: a kernel filesystem left out, nothing below it read, any other
/// entered; with one volume row.
fn taken_for(seen: &Seen, point: &Path, fs_type: &str, case: &str) {
    let reason = (fs_type == "bpf").then_some(Skip::Kernel);
    let rows = seen.rows();
    assert_eq!(seen.skipped.get(point), reason.as_ref(), "{case}: {rows:?}");
    let read = seen.entries.contains_key(&point.join("below"));
    assert_eq!(read, reason.is_none(), "{case}: {rows:?}");
    assert_eq!(
        rows_at(seen, point),
        [(fs_type, reason)],
        "{case}: {rows:?}"
    );
}

/// Walks a folder in which a filesystem of type `old` is unmounted, and one
/// of type `new` mounted in another folder on its id, before the walk lists
/// that folder: by each provider, from a shell's held root and without one,
/// with the folders in either order. In one of them the walk has met the
/// first mount by then, and takes each for what it is; in the other, the
/// control, it meets the second alone.
fn one_after_another(env: &TestEnv, root: &Path, old: &str, new: &str) {
    for how in HOW {
        for held in [true, false] {
            let mut met = Vec::new();
            for (one, two) in [("p", "q"), ("q", "p")] {
                let (m1, m2) = (root.join(one).join("m1"), root.join(two).join("m2"));
                fs::create_dir_all(&m1).unwrap();
                fs::create_dir_all(&m2).unwrap();
                let change = Change {
                    old: (old, &m1),
                    new: (new, &m2),
                    at: (&root.join(two), Step::Reads),
                };
                let seen = walk_through(env, root, how, held, &change);
                let case = format!("{}, held {held}, {one} then {two}", how.0);
                taken_for(&seen, &m2, new, &case);
                met.push(!rows_at(&seen, &m1).is_empty());
                if met.ends_with(&[true]) {
                    taken_for(&seen, &m1, old, &case);
                    let ids = [&m1, &m2].map(|m| seen.entries[m].mnt_id);
                    if ids[0] != ids[1] {
                        // Linux 6.8 on gives each mount an id of its own,
                        // above every id of the table's.
                        assert!(ids.iter().all(|&id| id > i32::MAX as u64), "{case}");
                        eprintln!("{case}: this kernel gives no id twice");
                    }
                }
                fs::remove_dir_all(root).unwrap();
            }
            met.sort_unstable();
            assert_eq!(met, [false, true], "{}, held {held}", how.0);
        }
    }
}

#[test]
#[ignore = "mounts filesystems as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_21_linux_a_mount_on_the_id_of_one_unmounted_is_left_out_for_what_it_is() {
    in_its_own_namespace(
        "p5_walk_21_linux_a_mount_on_the_id_of_one_unmounted_is_left_out_for_what_it_is",
        |env, dir| one_after_another(env, &dir.join("tree"), "tmpfs", "bpf"),
    );
}

#[test]
#[ignore = "mounts filesystems as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_21_linux_a_mount_on_the_id_of_one_unmounted_is_entered_for_what_it_is() {
    in_its_own_namespace(
        "p5_walk_21_linux_a_mount_on_the_id_of_one_unmounted_is_entered_for_what_it_is",
        |env, dir| one_after_another(env, &dir.join("tree"), "bpf", "tmpfs"),
    );
}

#[test]
#[ignore = "mounts filesystems as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_21_linux_a_mount_gone_since_its_listing_answers_for_no_other() {
    // The first mount is unmounted once its folder is listed, before the
    // walk looks at it, so what is read at its point is the mount around it:
    // no answer for the mount made on its id in the other folder.
    in_its_own_namespace(
        "p5_walk_21_linux_a_mount_gone_since_its_listing_answers_for_no_other",
        |env, dir| gone_since_its_listing(env, &dir.join("tree")),
    );
}

fn gone_since_its_listing(env: &TestEnv, root: &Path) {
    for how in HOW {
        for held in [true, false] {
            let mut listed = Vec::new();
            for (one, two) in [("p", "q"), ("q", "p")] {
                let (m1, m2) = (root.join(one).join("m1"), root.join(two).join("m2"));
                fs::create_dir_all(&m1).unwrap();
                fs::create_dir_all(&m2).unwrap();
                let change = Change {
                    old: ("tmpfs", &m1),
                    new: ("bpf", &m2),
                    at: (&root.join(one), Step::Listed),
                };
                let seen = walk_through(env, root, how, held, &change);
                let case = format!("{}, held {held}, {one} then {two}", how.0);
                // In the other order the second point was listed first, with
                // nothing mounted on it.
                listed.push(seen.entries[&m2].mnt_id != seen.entries[root].mnt_id);
                if listed.ends_with(&[true]) {
                    taken_for(&seen, &m2, "bpf", &case);
                    assert!(!seen.entries.contains_key(&m1.join("below")), "{case}");
                }
                fs::remove_dir_all(root).unwrap();
            }
            listed.sort_unstable();
            assert_eq!(listed, [false, true], "{}, held {held}", how.0);
        }
    }
}

#[test]
#[ignore = "mounts filesystems as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_21_linux_a_mount_made_after_another_was_read_is_read_for_itself() {
    // The mount table changes once the walk has read a mount, and before it
    // keeps what it read: that is of before the change, and no answer for
    // the mount made on the id. By path only, where the read is the
    // provider's.
    in_its_own_namespace(
        "p5_walk_21_linux_a_mount_made_after_another_was_read_is_read_for_itself",
        |env, dir| made_after_another_was_read(env, &dir.join("tree")),
    );
}

fn made_after_another_was_read(env: &TestEnv, root: &Path) {
    for how in HOW {
        let mut listed = Vec::new();
        for (one, two) in [("p", "q"), ("q", "p")] {
            let (m1, m2) = (root.join(one).join("m1"), root.join(two).join("m2"));
            fs::create_dir_all(&m1).unwrap();
            fs::create_dir_all(&m2).unwrap();
            let change = Change {
                old: ("tmpfs", &m1),
                new: ("bpf", &m2),
                at: (&m1, Step::MountRead),
            };
            let seen = walk_through(env, root, how, false, &change);
            // As above, the second point's folder can be listed first.
            listed.push(seen.entries[&m2].mnt_id != seen.entries[root].mnt_id);
            if listed.ends_with(&[true]) {
                let case = format!("{}, {one} then {two}", how.0);
                taken_for(&seen, &m2, "bpf", &case);
            }
            fs::remove_dir_all(root).unwrap();
        }
        listed.sort_unstable();
        assert_eq!(listed, [false, true], "{}", how.0);
    }
}

#[test]
#[ignore = "mounts filesystems as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_21_linux_a_mount_in_the_place_of_another_is_read_by_path_for_what_it_is() {
    // Without a held root a mount's volume is looked up by path, in the
    // table read at the walk's start, for its root. A mount is replaced by
    // another, at its point and on its id, before its folder is listed.
    in_its_own_namespace(
        "p5_walk_21_linux_a_mount_in_the_place_of_another_is_read_by_path_for_what_it_is",
        |env, dir| in_the_place_of_another(env, &dir.join("tree")),
    );
}

fn in_the_place_of_another(env: &TestEnv, root: &Path) {
    for how in HOW {
        for new in ["bpf", "ramfs"] {
            let point = root.join("p/m1");
            fs::create_dir_all(&point).unwrap();
            let change = Change {
                old: ("tmpfs", &point),
                new: (new, &point),
                at: (&root.join("p"), Step::Reads),
            };
            let seen = walk_through(env, root, how, false, &change);
            taken_for(&seen, &point, new, &format!("{}, {new}", how.0));
            fs::remove_dir_all(root).unwrap();
        }
    }
}

#[test]
#[ignore = "mounts a tmpfs as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_21_linux_links_into_one_mount_read_the_mount_table_as_one_does() {
    in_its_own_namespace(
        "p5_walk_21_linux_links_into_one_mount_read_the_mount_table_as_one_does",
        links_into_one_mount,
    );
}

/// Walks folders of links into the folders of one mount, one link and then
/// forty: the same reads of the mount table and the one volume row, by each
/// provider, from a held root and without one. A walk during which the table
/// changed, as when another test's mount point is removed, is made again.
fn links_into_one_mount(env: &TestEnv, dir: &Path) {
    let point = dir.join("mount");
    fs::create_dir(&point).unwrap();
    mount(env, "tmpfs", &point);
    for (links, name) in [(1, "one"), (40, "forty")] {
        fs::create_dir(dir.join(name)).unwrap();
        for i in 0..links {
            let target = point.join(format!("{name}{i}"));
            fs::create_dir_all(target.join("sub")).unwrap();
            std::os::unix::fs::symlink(&target, dir.join(name).join(format!("l{i}"))).unwrap();
        }
    }
    for (how, kernel) in HOW {
        for held in [true, false] {
            let walked = |name: &str| {
                let _band = answer_as(kernel);
                let inner: Box<dyn Provider> = if how == "fallback" {
                    crate::platform::fallback().unwrap()
                } else {
                    Box::new(LinuxProvider::new())
                };
                let provider = Changing {
                    inner: &*inner,
                    kernel,
                    change: &|_, _| {},
                };
                let root = dir.join(name);
                let opts = WalkOptions {
                    fallback: how == "fallback",
                    follow_symlinks: true,
                    held_root: held.then(|| hold(&root)),
                    ..WalkOptions::default()
                };
                let table = || fs::read("/proc/self/mountinfo").unwrap();
                let (listed, before) = (table(), TABLE_READS.load(Ordering::Relaxed));
                let seen = walk(&provider, &root, &opts);
                let reads = TABLE_READS.load(Ordering::Relaxed) - before;
                let case = format!("{how}, held {held}, {name}");
                let links = if name == "one" { 1 } else { 40 };
                assert_eq!(seen.entries.len(), 1 + 2 * links, "{case}");
                assert_eq!(rows_at(&seen, &point), [("tmpfs", None)], "{case}");
                assert_eq!(seen.volumes.len(), 2, "{case}: {:?}", seen.rows());
                (table() == listed).then_some(reads)
            };
            let reads = ["one", "forty"].map(|name| (0..50).find_map(|_| walked(name)).unwrap());
            eprintln!("{how}, held {held}: {reads:?} reads for one link and for forty");
            // One for the root's volume and one for the links'; with a held
            // root and the fallback provider, one for the root's id too.
            let each = 2 + usize::from(held && how == "fallback");
            assert_eq!(reads, [each, each], "{how}, held {held}");
        }
    }
}
