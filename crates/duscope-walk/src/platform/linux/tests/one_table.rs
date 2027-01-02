//! How often a checked walk reads the mount table, while no mount changes and
//! where it follows no links: once for the volumes it reads through
//! descriptors and once for the provider's lookups by path. The test mounts
//! filesystems: root, and `DUSCOPE_TEST_PLATFORM=1`. Every mount is made in a
//! mount namespace of a child process's own, and ends with it.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use duscope_testkit::TestEnv;

use super::super::LinuxProvider;
use super::super::mounts::TABLE_READS;
use crate::platform::posix;
use crate::{CheckedDir, Kind, ScanEvent, VolumeInfo, WalkOptions, walk_with};

/// The directory the child process mounts below.
const DIR: &str = "P5_WALK_20_DIR";

/// Mounts of each kind below the root: bind mounts, bind mounts whose source
/// was removed since, and tmpfs ones.
const EACH: usize = 12;

#[test]
#[ignore = "mounts filesystems as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_20_a_checked_walk_reads_the_mount_table_once() {
    let env = TestEnv::new();
    if let Some(dir) = std::env::var_os(DIR) {
        return in_a_namespace_of_its_own(&env, &PathBuf::from(dir));
    }
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    if posix::system::effective_uid() != 0 {
        duscope_testkit::skip("mounting needs root");
        return;
    }
    // A process of its own, so that no other test's reads are counted, in a
    // mount namespace of its own.
    let dir = fs::canonicalize(env.tmp_dir()).unwrap().join("one-table");
    fs::create_dir(&dir).unwrap();
    let name = "platform::linux::tests::one_table::\
                p5_walk_20_a_checked_walk_reads_the_mount_table_once";
    let out = env
        .command("unshare")
        .args(["--mount", "--propagation", "private"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", name, "--ignored", "--nocapture"])
        .env(DIR, &dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("1 passed"), "no child ran: {stdout}");
}

/// What a walk of `root` reports: its volumes, sorted, and how many files it
/// read; and how often it read the mount table.
fn scan(root: &Path, one_file_system: bool, held: bool) -> (Vec<VolumeInfo>, usize, usize) {
    let taken = || {
        let parent = CheckedDir::open(root.parent().unwrap()).unwrap();
        Arc::new(parent.hold(root.file_name().unwrap()).unwrap())
    };
    let opts = WalkOptions {
        one_file_system,
        held_root: held.then(taken),
        ..WalkOptions::default()
    };
    let (mut volumes, mut files) = (Vec::new(), 0);
    let before = TABLE_READS.load(Ordering::Relaxed);
    walk_with(&LinuxProvider::new(), root, &opts, |event| match event {
        ScanEvent::Entry(entry) => files += usize::from(entry.kind == Kind::File),
        ScanEvent::Volume(mut volume) => {
            // What the filesystem around the test has free moves.
            (volume.free_bytes, volume.used_bytes) = (0, None);
            volumes.push(volume);
        }
        _ => {}
    })
    .unwrap();
    let reads = TABLE_READS.load(Ordering::Relaxed) - before;
    volumes.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    (volumes, files, reads)
}

/// The child's part, below `dir`.
fn in_a_namespace_of_its_own(env: &TestEnv, dir: &Path) {
    let mount = |args: &[&OsStr]| {
        let out = env.command("mount").args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "mount {args:?}: {stderr}");
    };
    let (root, source) = (dir.join("root"), dir.join("source"));
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("f"), b"bound").unwrap();
    for i in 0..EACH {
        let bind = root.join(format!("bind{i}"));
        let gone = root.join(format!("gone{i}"));
        let tmpfs = root.join(format!("tmpfs{i}"));
        for point in [&bind, &gone, &tmpfs] {
            fs::create_dir_all(point).unwrap();
        }
        let removed = dir.join(format!("removed{i}"));
        fs::create_dir(&removed).unwrap();
        mount(&["--bind".as_ref(), removed.as_ref(), gone.as_ref()]);
        fs::remove_dir(&removed).unwrap();
        mount(&["--bind".as_ref(), source.as_ref(), bind.as_ref()]);
        let kind = ["-t", "tmpfs", "-o", "size=64k", "tmpfs"].map(OsStr::new);
        mount(&[&kind[..], &[tmpfs.as_ref()]].concat());
        fs::write(tmpfs.join("f"), b"memory").unwrap();
    }
    for one_file_system in [false, true] {
        let (volumes, files, reads) = scan(&root, one_file_system, true);
        let (by_path, files_by_path, _) = scan(&root, one_file_system, false);
        // The volumes and the files are those of a walk by path.
        assert_eq!(volumes.len(), 1 + 3 * EACH);
        assert_eq!(volumes, by_path, "-x {one_file_system}");
        assert_eq!(files, if one_file_system { 0 } else { 2 * EACH });
        assert_eq!(files, files_by_path, "-x {one_file_system}");
        // The walk's own table and the provider's, once each a walk: the
        // second walk of the process reads its own.
        assert_eq!(reads, 2, "-x {one_file_system}, {} mounts", 3 * EACH);
    }
}
