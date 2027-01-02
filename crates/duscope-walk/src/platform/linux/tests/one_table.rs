//! How often a checked walk reads the mount table, while no mount changes and
//! where it follows no links: once for the volumes it reads through
//! descriptors and once for the provider's lookups by path; and that it reads
//! the first again where a mount changed, or where a folder above one was
//! renamed. These tests mount filesystems: root, and
//! `DUSCOPE_TEST_PLATFORM=1`. Every mount is made in a mount namespace of a
//! child process's own, and ends with it.

use std::ffi::OsStr;
use std::fs;
use std::os::fd::AsFd as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier};
use std::thread;

use duscope_testkit::TestEnv;

use super::super::LinuxProvider;
use super::super::mounts::{TABLE_READS, WalkTable};
use crate::platform::posix;
use crate::{CheckedDir, Kind, NameRef, ScanEvent, VolumeInfo, WalkOptions, walk_with};

/// The directory the child process mounts below.
const DIR: &str = "P5_WALK_20_DIR";

/// Mounts of each kind below the root: bind mounts, bind mounts whose source
/// was removed since, and tmpfs ones.
const EACH: usize = 12;

/// Runs the test `name` of this file again in a child process, as root in a
/// mount namespace of its own, where [`DIR`] names a directory to mount
/// below: a process of its own, so that no other test's reads are counted.
fn in_a_namespace(env: &TestEnv, name: &str) {
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    if posix::system::effective_uid() != 0 {
        duscope_testkit::skip("mounting needs root");
        return;
    }
    let dir = fs::canonicalize(env.tmp_dir()).unwrap().join("mounts");
    fs::create_dir(&dir).unwrap();
    let out = env
        .command("unshare")
        .args(["--mount", "--propagation", "private"])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("platform::linux::tests::one_table::{name}"),
        ])
        .args(["--ignored", "--nocapture"])
        .env(DIR, &dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("1 passed"), "no child ran: {stdout}");
    eprint!("{stderr}");
}

/// Runs `program`, `mount` or `umount`, with `args`.
fn run(env: &TestEnv, program: &str, args: &[&OsStr]) {
    let out = env.command(program).args(args).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{program} {args:?}: {stderr}");
}

#[test]
#[ignore = "mounts filesystems as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_20_a_checked_walk_reads_the_mount_table_once() {
    let env = TestEnv::new();
    match std::env::var_os(DIR) {
        Some(dir) => count_the_reads(&env, Path::new(&dir)),
        None => in_a_namespace(&env, "p5_walk_20_a_checked_walk_reads_the_mount_table_once"),
    }
}

#[test]
#[ignore = "mounts filesystems as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_20_a_mount_in_the_place_of_another_is_read_again() {
    let env = TestEnv::new();
    match std::env::var_os(DIR) {
        Some(dir) => swap_the_mount(&env, Path::new(&dir)),
        None => in_a_namespace(
            &env,
            "p5_walk_20_a_mount_in_the_place_of_another_is_read_again",
        ),
    }
}

#[test]
#[ignore = "mounts filesystems as root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_20_a_mount_below_a_renamed_folder_is_found_where_it_is() {
    let env = TestEnv::new();
    match std::env::var_os(DIR) {
        Some(dir) => rename_above(&env, Path::new(&dir)),
        None => in_a_namespace(
            &env,
            "p5_walk_20_a_mount_below_a_renamed_folder_is_found_where_it_is",
        ),
    }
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

/// Mounts a tmpfs and a ramfs in turn at one place below `dir`, and has two
/// threads, which share the table of one walk, read it at once after each:
/// the kernel gives each the id and the device of the one before, so that
/// only the mark of the table's change tells them apart, and it gives that
/// once. Mounts beside it make the table long to read.
fn swap_the_mount(env: &TestEnv, dir: &Path) {
    let (source, point) = (dir.join("source"), dir.join("point"));
    fs::create_dir(&source).unwrap();
    fs::create_dir(&point).unwrap();
    for i in 0..200 {
        let beside = dir.join(format!("beside{i}"));
        fs::create_dir(&beside).unwrap();
        run(
            env,
            "mount",
            &["--bind".as_ref(), source.as_ref(), beside.as_ref()],
        );
    }
    let parent = fs::File::open(dir).unwrap();
    let name = NameRef::from("point");
    let table = WalkTable::default();
    let (mut before, mut same) = (None, 0);
    for round in 0..60 {
        let fs_type = ["tmpfs", "ramfs"][round % 2];
        let kind = ["-t", fs_type, fs_type].map(OsStr::new);
        run(env, "mount", &[&kind[..], &[point.as_ref()]].concat());
        let start = Barrier::new(2);
        let read = || {
            start.wait();
            table.mount_info_at(parent.as_fd(), &name).unwrap()
        };
        let seen = thread::scope(|scope| {
            let threads = [scope.spawn(read), scope.spawn(read)];
            threads.map(|thread| thread.join().unwrap())
        });
        for volume in &seen {
            assert_eq!(volume.fs_type, fs_type, "round {round}: {volume:?}");
            assert_eq!(volume.mount_point, point, "round {round}");
        }
        let entered = fs::File::open(&point).unwrap();
        assert_eq!(
            table.volume_of_fd(entered.as_fd()).unwrap().fs_type,
            fs_type
        );
        drop(entered);
        // A mount from before the change is in the table read again too.
        let beside = format!("beside{round}");
        let other = table.mount_info_at(parent.as_fd(), &NameRef::from(beside.as_str()));
        assert_eq!(other.unwrap().mount_point, dir.join(beside));
        let ident = Some((seen[0].mnt_id, seen[0].dev));
        same += usize::from(ident == before);
        before = ident;
        run(env, "umount", &[point.as_ref()]);
    }
    // Other mounts made on the machine meanwhile can take the id.
    eprintln!("{same} of 59 mounts had the id and the device of the one before");
}

/// Renames the folder above a tmpfs and above a bind mount whose source was
/// removed, over and over, which the kernel does not mark, and has one walk's
/// table give each mount's point after each rename: by the mount's name in its
/// folder, and by a descriptor of the mount's root and of a folder in it. The
/// first lookup after a rename reads the table once; no other reads it.
fn rename_above(env: &TestEnv, dir: &Path) {
    let (folder, source) = (dir.join("above0"), dir.join("source"));
    for made in ["tmpfs", "gone"].map(|name| folder.join(name)) {
        fs::create_dir_all(made).unwrap();
    }
    fs::create_dir(&source).unwrap();
    let (tmpfs, gone) = (folder.join("tmpfs"), folder.join("gone"));
    let kind = ["-t", "tmpfs", "tmpfs"].map(OsStr::new);
    run(env, "mount", &[&kind[..], &[tmpfs.as_ref()]].concat());
    fs::create_dir(tmpfs.join("in")).unwrap();
    let bind = ["--bind".as_ref(), source.as_ref(), gone.as_ref()];
    run(env, "mount", &bind);
    fs::remove_dir(&source).unwrap();
    let open = |path: &Path| fs::File::open(path).unwrap();
    let parent = open(&folder);
    let held = ["tmpfs", "tmpfs/in", "gone"].map(|name| open(&folder.join(name)));
    let table = WalkTable::default();
    let by_fd = |held: &fs::File| table.volume_of_fd(held.as_fd()).unwrap().mount_point;
    let by_name = |name: &str| {
        let volume = table.mount_info_at(parent.as_fd(), &NameRef::from(name));
        volume.unwrap().mount_point
    };
    let reads = || TABLE_READS.load(Ordering::Relaxed);
    let mut now = folder.clone();
    for round in 0..10 {
        if round > 0 {
            let next = dir.join(format!("above{round}"));
            fs::rename(&now, &next).unwrap();
            now = next;
        }
        let before = reads();
        let mut lookups: [(&str, &dyn Fn() -> PathBuf); 5] = [
            ("tmpfs", &|| by_name("tmpfs")),
            ("gone", &|| by_name("gone")),
            ("tmpfs", &|| by_fd(&held[0])),
            ("tmpfs", &|| by_fd(&held[1])),
            ("gone", &|| by_fd(&held[2])),
        ];
        // Each of them is the first after a rename in turn.
        lookups.rotate_left(round % 5);
        for (name, lookup) in lookups {
            assert_eq!(lookup(), now.join(name), "round {round}");
            assert_eq!(reads() - before, 1, "round {round}");
        }
    }
}

/// Counts the reads of the table by a walk of mounts below `dir`, at names
/// the table escapes among them.
fn count_the_reads(env: &TestEnv, dir: &Path) {
    let mount = |args: &[&OsStr]| run(env, "mount", args);
    let (root, source) = (dir.join("root"), dir.join("source"));
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("f"), b"bound").unwrap();
    for i in 0..EACH {
        let bind = root.join(format!("bind {i}"));
        let gone = root.join(format!("gone\\{i}"));
        let tmpfs = root.join(format!("tmpfs\t{i}"));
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
