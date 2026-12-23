//! P5-CORE-20: a volume mounted, since the scan, on a directory below the
//! root, and one the scan crossed onto that is no longer mounted. Mounting
//! or unmounting a volume changes no directory of the volume that holds the
//! mount point, so the history reports nothing, and the mount point's
//! parent, its times unchanged, would be taken from the saved scan whole.
//! The plan compares the mount table, read once through the provider, with
//! the saved scan.
//!
//! The rule's tests give it a mount table made by hand; the plan's, a
//! provider whose table is. The platform test mounts a real volume (Linux,
//! as root): Linux keeps no change history, so a scripted one that reports
//! nothing, as `FSEvents` reports nothing for a mount on the covering
//! volume, stands in for it, and the plan and the merge run with the Linux
//! provider and its mount table. macOS's, on a disk image and the real
//! history, is `duscope/tests/incremental.rs`.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::fsevents::Replay;
use duscope_walk::{
    Attrs, DirHandle, Entry, MountPoint, Provider, ScanError, VolumeInfo, WalkOptions, provider,
};

use super::super::mounted;
use super::{
    Changes, Checks, Fallback, MAX_AGE_NS, Saved, SavedDir, SavedVolume, Stop, assert_same, by_dev,
    file, full, incremental_by, opts, plan, scan_mark, script, settled_ns,
};
use crate::index::writer::EXCLUDED;

/// A saved scan made by hand: `dirs`, each a path below the root (`""` the
/// root itself), its device and its flags, parents first and each subtree's
/// ids together, as the layout keeps them; `volumes`, each device the scan
/// met and whether it entered it.
fn saved(dirs: &[(&str, u64, u32)], volumes: &[(u64, bool)]) -> Saved {
    use std::collections::HashMap;
    let id = |at: usize| u32::try_from(at).unwrap();
    let mut rows: Vec<SavedDir> = Vec::new();
    let mut children: HashMap<u32, HashMap<Box<[u8]>, usize>> = HashMap::new();
    for (at, &(path, dev, flags)) in dirs.iter().enumerate() {
        let below = |other: &str| {
            other.len() > path.len()
                && other.starts_with(path)
                && (path.is_empty() || other.as_bytes()[path.len()] == b'/')
        };
        let last = dirs
            .iter()
            .rposition(|&(other, _, _)| below(other))
            .unwrap_or(at);
        let (parent, name) = match path.rfind('/') {
            Some(slash) => (&path[..slash], &path[slash + 1..]),
            None => ("", path),
        };
        let parent = if path.is_empty() {
            0
        } else {
            id(dirs.iter().position(|&(p, _, _)| p == parent).unwrap())
        };
        if !path.is_empty() {
            children
                .entry(parent)
                .or_default()
                .insert(name.as_bytes().into(), at);
        }
        rows.push(SavedDir {
            id: id(at),
            last_id: id(last),
            parent,
            name: name.as_bytes().into(),
            mtime: 0,
            ctime: 0,
            dev,
            flags,
            errors: None,
        });
    }
    let volumes: Vec<SavedVolume> = volumes
        .iter()
        .map(|&(dev, entered)| SavedVolume {
            dev,
            mnt_id: dev,
            mount_point: format!("/v{dev}").into_bytes(),
            fs_type: "apfs".to_owned(),
            read_only: false,
            entered,
            reason: None,
            case_sensitive: None,
            normalization: String::new(),
            mark: entered.then(scan_mark),
            total_bytes: None,
            free_bytes: None,
            options: Vec::new(),
        })
        .collect();
    Saved {
        dirs: rows,
        children,
        by_dev: by_dev(&volumes),
        volumes,
        attrs: Attrs::Basic,
        excluded_files: 0,
        clones_unavailable: false,
    }
}

/// A mount table made by hand.
fn table(mounts: &[(&str, u64)]) -> Vec<MountPoint> {
    mounts
        .iter()
        .map(|&(path, dev)| MountPoint {
            path: PathBuf::from(path),
            dev,
        })
        .collect()
}

/// What the rule marks for reading in `saved`, rooted at `/r`, by `mounts`:
/// the paths read whole, and the saved directories read whole, by path.
fn marked(saved: &Saved, mounts: &[(&str, u64)]) -> (HashSet<String>, HashSet<String>) {
    let mut changes = Changes::default();
    mounted(saved, Path::new("/r"), &table(mounts), &mut changes);
    let deep = changes
        .deep
        .iter()
        .map(|rel| String::from_utf8(rel.clone()).unwrap())
        .collect();
    let deep_saved = changes
        .deep_saved
        .iter()
        .map(|&id| String::from_utf8(saved.rel(saved.dir(id).unwrap())).unwrap())
        .collect();
    (deep, deep_saved)
}

fn set(paths: &[&str]) -> HashSet<String> {
    paths.iter().map(|&p| p.to_owned()).collect()
}

/// The root on device 1, entered volumes on 2 (at `v`), 4 (at `k`) and 5
/// (at `w`), and ones not entered on 3 (at `n`) and 6 (at `q`); `e`
/// excluded by a pattern; the rest plain directories.
fn tree() -> Saved {
    saved(
        &[
            ("", 1, 0),
            ("a", 1, 0),
            ("a/b", 1, 0),
            ("a/b/c", 1, 0),
            ("e", 1, EXCLUDED),
            ("k", 4, 0),
            ("n", 3, 0),
            ("q", 6, 0),
            ("s", 1, 0),
            ("v", 2, 0),
            ("v/x", 2, 0),
            ("w", 5, 0),
            ("w/y", 5, 0),
        ],
        &[
            (1, true),
            (2, true),
            (3, false),
            (4, true),
            (5, true),
            (6, false),
        ],
    )
}

/// Every volume of [`tree`] still mounted where the scan met it.
const MOUNTED: [(&str, u64); 7] = [
    ("/", 9),
    ("/r", 1),
    ("/r/k", 4),
    ("/r/n", 3),
    ("/r/q", 6),
    ("/r/v", 2),
    ("/r/w", 5),
];

#[test]
fn p5_core_20_a_volume_mounted_on_a_directory_the_scan_read_is_read() {
    let mut mounts = MOUNTED.to_vec();
    // Two levels below the root, on a plain directory the scan read.
    mounts.push(("/r/a/b", 7));
    let (deep, deep_saved) = marked(&tree(), &mounts);
    assert_eq!(deep, set(&["a/b"]));
    assert!(deep_saved.is_empty(), "{deep_saved:?}");
    // Its parent is read with it, whose listing finds the boundary.
    let saved = tree();
    let mut changes = Changes::default();
    mounted(&saved, Path::new("/r"), &table(&mounts), &mut changes);
    changes.close(&saved);
    for above in [&b""[..], &b"a"[..]] {
        assert!(changes.above.contains(above), "{above:?}");
    }
}

#[test]
fn p5_core_20_a_volume_the_scan_held_where_it_is_mounted_is_not_read_for_it() {
    // Each volume where the scan met it, entered (2, 4, 5) or not (3, 6),
    // on the device it had: nothing is read.
    let (deep, deep_saved) = marked(&tree(), &MOUNTED);
    assert!(deep.is_empty(), "{deep:?}");
    assert!(deep_saved.is_empty(), "{deep_saved:?}");
}

#[test]
fn p5_core_20_a_mount_outside_the_root_or_at_it_is_ignored() {
    let mut mounts = MOUNTED.to_vec();
    mounts.extend([
        ("/other/m", 10),
        ("/rr/m", 11),
        ("/", 12),
        ("/r", 13),
        // Below a directory the scan did not read: excluded, or not there.
        ("/r/e/m", 14),
        ("/r/new/m", 15),
        // Below a volume mounted since, in a directory the scan never saw.
        ("/r/a/b", 7),
        ("/r/a/b/fresh/m", 16),
    ]);
    let (deep, deep_saved) = marked(&tree(), &mounts);
    assert_eq!(deep, set(&["a/b"]));
    assert!(deep_saved.is_empty(), "{deep_saved:?}");
}

#[test]
fn p5_core_20_a_mount_the_scan_cannot_speak_for_is_read() {
    let mut mounts: Vec<(&str, u64)> = MOUNTED.into_iter().filter(|&(_, dev)| dev != 2).collect();
    mounts.extend([
        // A bind mount of the root's own filesystem, whose device is the
        // directory's: the scan held an ordinary directory there.
        ("/r/s", 1),
        // Two stacked on a volume the scan entered: only the top one is
        // seen, and the table does not say which.
        ("/r/k", 8),
        // Another volume where the scan entered one, which went: read by
        // its path, and by the saved directory it covered.
        ("/r/v", 17),
        // A mount in a directory of an entered volume, which the scan did
        // not see there.
        ("/r/w/y/m", 18),
        // On a directory an exclude matched: its row is read again.
        ("/r/e", 19),
    ]);
    let (deep, deep_saved) = marked(&tree(), &mounts);
    assert_eq!(deep, set(&["s", "k", "v", "w/y/m", "e"]));
    assert_eq!(deep_saved, set(&["v"]));
}

#[test]
fn p5_core_20_a_volume_no_longer_mounted_is_read_where_the_scan_crossed_onto_it() {
    // 5 (entered, at `w`) and 6 (not entered, at `q`) are gone: the
    // directories they covered are read whole, by their ids.
    let mounts: Vec<(&str, u64)> = MOUNTED
        .into_iter()
        .filter(|&(_, dev)| dev != 5 && dev != 6)
        .collect();
    let (deep, deep_saved) = marked(&tree(), &mounts);
    assert!(deep.is_empty(), "{deep:?}");
    assert_eq!(deep_saved, set(&["w", "q"]));
    // A device listed anywhere is not gone: a volume mounted elsewhere too
    // (macOS's Data volume is reached through a firmlink as well as at its
    // mount point), and the root's, which the table spells another way.
    let mounts = [("/", 9), ("/elsewhere", 2), ("/elsewhere/k", 4)];
    let saved = saved(
        &[("", 1, 0), ("k", 4, 0), ("v", 2, 0), ("v/x", 2, 0)],
        &[(1, true), (2, true), (4, true)],
    );
    let (_, deep_saved) = marked(&saved, &mounts);
    assert!(deep_saved.is_empty(), "{deep_saved:?}");
}

/// The platform's provider, whose mount table is `table`, or fails to be
/// read with that error.
struct Table {
    inner: Box<dyn Provider>,
    table: Result<Vec<MountPoint>, io::ErrorKind>,
}

impl Provider for Table {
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
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }

    fn mounts(&self, _dir: &Path) -> io::Result<Vec<MountPoint>> {
        self.table.clone().map_err(io::Error::from)
    }
}

/// A tree whose `d1/s1` a mount table made by hand says a volume is
/// mounted on, rescanned with a history that reports nothing: the plan
/// asks its provider for the table and reads the mount point and its
/// parent, and the rescan equals a full scan. A provider that reads no
/// table leaves the history alone; one whose table fails falls back.
#[test]
fn p5_core_20_the_plan_reads_what_its_providers_mount_table_shows() {
    let env = TestEnv::new();
    let base = std::fs::canonicalize(env.tmp_dir()).unwrap();
    let root = base.join("tree");
    for d in 0..4 {
        for s in 0..4 {
            file(&root.join(format!("d{d}/s{s}/t/f")), 10);
        }
    }
    let (parent, _) = full(&root, &base.join("parent"), "parent", settled_ns(), "{}");
    let quiet = |under: &Path| {
        Ok(Replay {
            root: under.to_owned(),
            history_done: true,
            ..Replay::default()
        })
    };
    let history = script(&quiet);
    let real = provider(&opts()).unwrap().mounts(&root);
    let mut mounts: Vec<MountPoint> = match real {
        Ok(mounts) => mounts,
        Err(e) => panic!("the platform's provider reads its mount table: {e}"),
    };
    mounts.push(MountPoint {
        path: root.join("d1/s1"),
        dev: u64::MAX,
    });
    let rescan = |table: Result<Vec<MountPoint>, io::ErrorKind>, dir: &str| {
        let by = Table {
            inner: provider(&opts()).unwrap(),
            table,
        };
        incremental_by(&by, &opts(), &parent, &root, &base.join(dir), &history)
    };

    let (merged, done, _) = rescan(Ok(mounts), "mounted").unwrap();
    let (fresh, _) = full(&root, &base.join("fresh"), "fresh", settled_ns(), "{}");
    assert_same(&merged, &fresh);
    let (_, alone, _) = rescan(Err(io::ErrorKind::Unsupported), "unsupported").unwrap();
    // Beside what the history alone reads: d1, and d1/s1 with its t.
    assert_eq!(done.rescanned_dirs, alone.rescanned_dirs + 3);

    let checks = Checks {
        now_ns: parent.meta().started_at + 3_600_000_000_000,
        max_age_ns: MAX_AGE_NS,
        tool_version: "0.0.0",
        costs: None,
    };
    let failing = Table {
        inner: provider(&opts()).unwrap(),
        table: Err(io::ErrorKind::PermissionDenied),
    };
    match plan(&parent, &checks, &history, &failing) {
        Err(Stop::Fallback(reason, detail)) => {
            assert_eq!(reason, Fallback::HistoryGone);
            assert!(detail.contains("mount table"), "{detail}");
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::path::{Path, PathBuf};

    use duscope_testkit::TestEnv;
    use duscope_walk::fsevents::Replay;

    use super::super::{assert_same, file, full, incremental, script, settled_ns};

    /// Whether the platform tests run here as root, as mounting needs; notes
    /// why not otherwise (`duscope_testkit::skip`, which fails in CI).
    fn as_root(env: &TestEnv) -> bool {
        if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
            eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
            return false;
        }
        let uid = env.command("id").arg("-u").output().unwrap();
        if String::from_utf8_lossy(&uid.stdout).trim() != "0" {
            duscope_testkit::skip("mounting needs root");
            return false;
        }
        true
    }

    /// Runs `program` with `args` in the test environment, failing the test
    /// on an error.
    fn run(env: &TestEnv, program: &str, args: &[&dyn AsRef<std::ffi::OsStr>]) {
        let out = env.command(program).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{program}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Unmounts its point however the test ends.
    struct Mounted<'a>(&'a TestEnv, PathBuf);

    impl Drop for Mounted<'_> {
        fn drop(&mut self) {
            let _ = self.0.command("umount").arg(&self.1).output();
        }
    }

    /// The rows of `index`'s files named `name`.
    fn named(index: &crate::index::Index, name: &str) -> i64 {
        index
            .db()
            .query_row(
                "SELECT count(*) FROM files WHERE name = ?1",
                [name.as_bytes()],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// A tree of 10,101 directories, an ext4 image mounted after its scan
    /// on `d10/s10`, two levels below the root, and nothing else changed:
    /// the rescan reads the volume and equals a full scan. Then the volume
    /// is unmounted, and the rescan of the full scan that entered it reads
    /// the directory it covered instead. The post-check reads 1,000 of the
    /// directories taken from the saved scan, a tenth, so it seldom finds
    /// the covered one in the rescan's place.
    #[test]
    #[ignore = "mounts an ext4 image as root; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_core_20_linux_a_volume_mounted_below_the_root_is_read() {
        let env = TestEnv::new();
        if !as_root(&env) {
            return;
        }
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        let root = base.join("tree");
        for d in 0..100 {
            for s in 0..100 {
                fs::create_dir_all(root.join(format!("d{d:02}/s{s:02}"))).unwrap();
            }
        }
        for d in [0, 10, 20, 30] {
            file(&root.join(format!("d{d:02}/file.txt")), 300);
        }
        let covered = root.join("d10/s10");
        let index = base.join("index");
        let (parent, _) = full(&root, &index, "parent", settled_ns(), "{}");

        let image = base.join("ext4.img");
        run(&env, "truncate", &[&"-s", &"32M", &image]);
        run(&env, "mkfs.ext4", &[&"-q", &"-F", &image]);
        run(&env, "mount", &[&"-o", &"loop", &image, &covered]);
        let mounted = Mounted(&env, covered.clone());
        file(&covered.join("sub/payload.bin"), 2 << 20);
        let quiet = |under: &Path| {
            Ok(Replay {
                root: under.to_owned(),
                history_done: true,
                ..Replay::default()
            })
        };

        let (merged, done) =
            incremental(&parent, &root, &base.join("mounted"), &script(&quiet)).unwrap();
        let (fresh, _) = full(&root, &index, "fresh", settled_ns(), "{}");
        assert_same(&merged, &fresh);
        assert_eq!(named(&merged, "payload.bin"), 1);
        assert!(
            done.rescanned_dirs < 100,
            "{} directories read",
            done.rescanned_dirs
        );

        drop(mounted);
        let (unmounted, _) =
            incremental(&fresh, &root, &base.join("unmounted"), &script(&quiet)).unwrap();
        let (uncovered, _) = full(&root, &index, "uncovered", settled_ns(), "{}");
        assert_same(&unmounted, &uncovered);
        assert_eq!(named(&unmounted, "payload.bin"), 0);
    }
}
