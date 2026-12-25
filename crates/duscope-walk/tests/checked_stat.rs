//! P5-SEC-07: what an MCP tool reads of the tree at the path it bound, it
//! reads through descriptors. `CheckedDir::stat` reads one entry of a
//! directory `CheckedDir::open` reached from `/` without following a link
//! in any component, and reads a link as the link; a walk of a root held
//! open through descriptors (`CheckedDir::hold`, `WalkOptions::held_root`)
//! reads that root, its volume and its entries, whatever its path leads to.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use duscope_testkit::TestEnv;
use duscope_walk::{
    Attrs, CheckedDir, DirId, Kind, RemoveError, ScanEvent, VolumeInfo, WalkError, WalkOptions,
    walk,
};

/// `root/inside` (a directory holding `file`, 3,000 bytes, and `sub/deep`)
/// and `root/outside` (a directory holding `file`, 9,000 bytes), and links
/// to each: `root/inside/to-file` to the outside file, `root/inside/to-dir`
/// to the outside directory.
fn tree(env: &TestEnv) -> PathBuf {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("root");
    fs::create_dir_all(root.join("inside/sub/deep")).unwrap();
    fs::create_dir_all(root.join("outside")).unwrap();
    fs::write(root.join("inside/file"), vec![1u8; 3000]).unwrap();
    fs::write(root.join("outside/file"), vec![2u8; 9000]).unwrap();
    symlink(root.join("outside/file"), root.join("inside/to-file")).unwrap();
    symlink(root.join("outside"), root.join("inside/to-dir")).unwrap();
    root
}

/// `path`'s device and inode, read without following a final link.
fn ident(path: &Path) -> (u64, u64) {
    let meta = fs::symlink_metadata(path).unwrap();
    (meta.dev(), meta.ino())
}

/// The creation time a walk of `dir` reading full attributes gives its entry
/// `name`.
fn walked_btime(dir: &Path, name: &str) -> Option<i64> {
    let opts = WalkOptions {
        attrs: Attrs::Full,
        ..WalkOptions::default()
    };
    let mut btime = None;
    walk(dir, &opts, |event| {
        if let ScanEvent::Entry(entry) = event
            && entry.parent == DirId::ROOT
            && entry.dir != Some(DirId::ROOT)
            && entry.name.as_bytes() == name.as_bytes()
        {
            btime = Some(entry.full.unwrap().btime_ns);
        }
    })
    .unwrap();
    btime.unwrap()
}

#[test]
fn p5_sec_07_checked_stat_reads_an_entry_as_lstat_does() {
    let env = TestEnv::new();
    let root = tree(&env);
    let dir = CheckedDir::open(&root.join("inside")).unwrap();
    let stat = dir.stat(OsStr::new("file")).unwrap();
    let meta = fs::symlink_metadata(root.join("inside/file")).unwrap();
    assert_eq!(stat.kind, Kind::File);
    assert_eq!(stat.ident(), (meta.dev(), meta.ino()));
    assert_eq!(stat.mode, meta.mode());
    assert_eq!(stat.nlink, meta.nlink());
    assert_eq!((stat.uid, stat.gid), (meta.uid(), meta.gid()));
    assert_eq!(stat.size, 3000);
    assert_eq!(stat.blocks, meta.blocks());
    assert_eq!(
        stat.mtime_ns,
        meta.mtime() * 1_000_000_000 + meta.mtime_nsec()
    );
    assert_eq!(
        stat.ctime_ns,
        meta.ctime() * 1_000_000_000 + meta.ctime_nsec()
    );
    // The creation time where the system keeps one, as std reads it, or
    // where std reads none (a musl build's std does not call `statx`), as a
    // walk reading full attributes does, by a call of its own.
    let btime = meta
        .created()
        .ok()
        .map(|t| {
            i64::try_from(t.duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()).unwrap()
        })
        .or_else(|| walked_btime(&root.join("inside"), "file"));
    assert_eq!(stat.btime_ns, btime);
    let sub = dir.stat(OsStr::new("sub")).unwrap();
    assert_eq!(sub.kind, Kind::Dir);
    assert_eq!(sub.ident(), ident(&root.join("inside/sub")));
}

#[test]
fn p5_sec_07_checked_stat_reads_a_link_as_the_link_never_what_it_leads_to() {
    let env = TestEnv::new();
    let root = tree(&env);
    let dir = CheckedDir::open(&root.join("inside")).unwrap();
    for (name, target) in [("to-file", "outside/file"), ("to-dir", "outside")] {
        let stat = dir.stat(OsStr::new(name)).unwrap();
        assert_eq!(stat.kind, Kind::Symlink, "{name}");
        assert_eq!(
            stat.ident(),
            ident(&root.join("inside").join(name)),
            "{name}"
        );
        assert_ne!(stat.ident(), ident(&root.join(target)), "{name}");
    }
}

#[test]
fn p5_sec_07_checked_stat_a_link_in_any_component_is_never_followed() {
    let env = TestEnv::new();
    let root = tree(&env);
    // The link as a directory on the way: the open fails, at the link.
    match CheckedDir::open(&root.join("inside/to-dir")) {
        Err(RemoveError::Changed { path }) => assert_eq!(path, root.join("inside/to-dir")),
        other => panic!("{other:?}"),
    }
    // Further down, and with a real directory turned into a link since the
    // path was read: the same.
    fs::rename(root.join("inside/sub"), root.join("sub-moved")).unwrap();
    symlink(root.join("outside"), root.join("inside/sub")).unwrap();
    match CheckedDir::open(&root.join("inside/sub/deep")) {
        Err(RemoveError::Changed { path }) => assert_eq!(path, root.join("inside/sub")),
        other => panic!("{other:?}"),
    }
    // A file where a directory was is no way through either.
    match CheckedDir::open(&root.join("inside/file/x")) {
        Err(RemoveError::Changed { .. }) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn p5_sec_07_checked_stat_a_missing_entry_is_not_found() {
    let env = TestEnv::new();
    let root = tree(&env);
    let dir = CheckedDir::open(&root.join("inside")).unwrap();
    let error = dir.stat(OsStr::new("gone")).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    // More than one name is refused, never looked up.
    for name in ["sub/deep", "..", ".", ""] {
        let error = dir.stat(OsStr::new(name)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name:?}");
    }
}

/// The sizes of the entries a walk of `root` under `opts` delivers, the
/// volumes it reports, and how it ended.
fn walked(root: &Path, opts: &WalkOptions) -> (Vec<u64>, Vec<VolumeInfo>, Result<(), WalkError>) {
    let (mut sizes, mut volumes) = (Vec::new(), Vec::new());
    let ended = walk(root, opts, |event| match event {
        ScanEvent::Entry(entry) => sizes.push(entry.apparent),
        ScanEvent::Volume(volume) => volumes.push(volume),
        _ => {}
    })
    .map(drop);
    (sizes, volumes, ended)
}

/// `name` in the directory `dir`, held open as a walk's root.
fn held(dir: &Path, name: &str) -> WalkOptions {
    let held = CheckedDir::open(dir)
        .unwrap()
        .hold(OsStr::new(name))
        .unwrap();
    WalkOptions {
        held_root: Some(Arc::new(held)),
        ..WalkOptions::default()
    }
}

#[test]
fn p5_sec_07_a_walk_of_a_held_root_reads_that_directory_whatever_its_path_leads_to() {
    let env = TestEnv::new();
    let root = tree(&env);
    let bound = root.join("inside/sub");
    fs::write(bound.join("deep/kept"), vec![3u8; 4000]).unwrap();
    // Unchanged, the walk reads it as any other does, and reports the same
    // volume.
    let opts = held(&root.join("inside"), "sub");
    let (sizes, volumes, ended) = walked(&bound, &opts);
    ended.unwrap();
    assert!(sizes.contains(&4000), "{sizes:?}");
    let (_, by_path, ended) = walked(&bound, &WalkOptions::default());
    ended.unwrap();
    assert_eq!(volumes.len(), 1, "{volumes:?}");
    assert_eq!(
        (&volumes[0].mount_point, &volumes[0].fs_type, volumes[0].dev),
        (&by_path[0].mount_point, &by_path[0].fs_type, by_path[0].dev)
    );
    // Held, and then its path made to lead elsewhere through a link on the
    // way: the walk reads the directory it holds, never the one the path
    // leads to now.
    let opts = held(&root.join("inside"), "sub");
    fs::rename(root.join("inside"), root.join("inside-moved")).unwrap();
    fs::create_dir_all(root.join("outside-tree/sub/deep")).unwrap();
    fs::write(root.join("outside-tree/sub/deep/secret"), vec![4u8; 7000]).unwrap();
    symlink(root.join("outside-tree"), root.join("inside")).unwrap();
    let (sizes, _, ended) = walked(&bound, &opts);
    ended.unwrap();
    assert!(sizes.contains(&4000), "{sizes:?}");
    assert!(!sizes.contains(&7000), "{sizes:?}");
    // Without the hold it reads what the path leads to, as a walk from a
    // shell does.
    let (sizes, _, ended) = walked(&bound, &WalkOptions::default());
    ended.unwrap();
    assert!(sizes.contains(&7000), "{sizes:?}");
}

#[test]
fn p5_sec_07_a_held_root_that_is_no_longer_of_its_kind_reads_nothing() {
    let env = TestEnv::new();
    let root = tree(&env);
    // A file held, then a directory in its place.
    let opts = held(&root.join("inside"), "file");
    fs::remove_file(root.join("inside/file")).unwrap();
    fs::create_dir(root.join("inside/file")).unwrap();
    fs::write(root.join("inside/file/x"), vec![5u8; 6000]).unwrap();
    let (sizes, _, ended) = walked(&root.join("inside/file"), &opts);
    assert!(
        matches!(ended, Err(WalkError::RootChanged { .. })),
        "{ended:?}"
    );
    assert!(!sizes.contains(&6000), "{sizes:?}");
    // A link held is read as the link, and refused.
    let opts = held(&root.join("inside"), "to-dir");
    let (sizes, _, ended) = walked(&root.join("inside/to-dir"), &opts);
    assert!(
        matches!(ended, Err(WalkError::RootChanged { .. })),
        "{ended:?}"
    );
    assert!(!sizes.contains(&9000), "{sizes:?}");
    // Nothing there: not held.
    let error = CheckedDir::open(&root.join("inside"))
        .unwrap()
        .hold(OsStr::new("absent"))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}
