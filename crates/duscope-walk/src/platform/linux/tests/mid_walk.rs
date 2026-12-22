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
use std::sync::{Arc, Once};

use duscope_testkit::TestEnv;

use super::super::LinuxProvider;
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
