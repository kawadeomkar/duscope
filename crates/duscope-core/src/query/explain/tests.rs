//! P2-QRY-04: `explain`'s facts against the reference fixture tree.

use std::cell::Cell;
use std::ffi::OsString;
use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::{Attrs, MemProvider, WalkOptions, walk, walk_with};

use super::{ExplainQuery, explain, explain_unindexed};
use crate::CoreError;
use crate::arena::Arena;
use crate::git;
use crate::index::reader::tests::{Figures, small_index};
use crate::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use crate::query::tests::PATH_NAMES;
use crate::resolve::resolve_in_index;
use crate::rollup::roll_up;
use crate::rules::Caches;

thread_local! {
    /// How many `files` rows `explain --clones` has read on this thread
    /// ([`super::files_under`]).
    pub(super) static ROWS: Cell<usize> = const { Cell::new(0) };
    /// The most bytes of path it has held at once on this thread.
    pub(super) static PATH_BYTES: Cell<usize> = const { Cell::new(0) };
}

fn meta(root: &Path) -> ScanMeta {
    ScanMeta {
        scan_id: ScanId::new(b"explain", 1, [0; 8]),
        root: root.as_os_str().as_encoded_bytes().to_vec(),
        root_as_given: root.as_os_str().as_encoded_bytes().to_vec(),
        started_at: 1,
        finished_at: 2,
        options: "{}".to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 4,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    }
}

fn index_of(root: &Path, events: impl FnOnce(&mut Arena), dir: &Path) -> Index {
    let mut arena = Arena::new(Attrs::Basic);
    events(&mut arena);
    let rollup = roll_up(&mut arena);
    let meta = meta(root);
    IndexWriter::write(&arena, &rollup, &meta, dir).unwrap();
    Index::open(&index_path(dir, &meta.scan_id)).unwrap()
}

fn no_env(_: &str) -> Option<OsString> {
    None
}

/// The reference fixture's root and an index of it.
fn fixture(env: &TestEnv) -> (PathBuf, Index) {
    let root = fs::canonicalize(env.fixtures().root()).unwrap();
    let index = index_of(
        &root,
        |arena| {
            walk(&root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
        },
        &env.tmp_dir(),
    );
    (root, index)
}

#[test]
fn p2_qry_04_links_inside_and_outside_the_path() {
    let env = TestEnv::new();
    let (root, index) = fixture(&env);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let facts = |rel: &str| {
        let id = resolve_in_index(&index, &root.join(rel)).unwrap();
        explain(&index, id, &q).unwrap()
    };
    // One inode linked four times, from three directories.
    let original = facts("cases/hard-links/a/original.bin");
    assert_eq!(original.nlink, Some(4));
    assert_eq!(original.links_outside_subtree, Some(3));
    assert_eq!(original.freeable_now_bytes, Some(0));
    assert_eq!(original.freeable_kind, Some("lower_bound"));
    // a/ holds two of the four: deleting it frees its own blocks (none on
    // APFS, a block on ext4), not the file's.
    let a = facts("cases/hard-links/a");
    assert_eq!(a.links_outside_subtree, Some(2));
    assert_eq!(
        (a.freeable_now_bytes, a.freeable_kind),
        (
            Some(a.allocated_bytes - original.allocated_bytes),
            Some("lower_bound")
        )
    );
    // The case's root holds all four, and the pair's both: exact.
    let all = facts("cases/hard-links");
    assert_eq!(all.links_outside_subtree, Some(0));
    assert_eq!(all.freeable_now_bytes, Some(all.allocated_bytes));
    assert_eq!((all.freeable_kind, all.confidence), (Some("exact"), "high"));
    let pair = facts("cases/hard-links/pair");
    assert_eq!(
        (pair.links_outside_subtree, pair.freeable_kind),
        (Some(0), Some("exact"))
    );
    // A later link is uncharged: deleting it frees nothing.
    let later = facts("cases/hard-links/b/other-dir.bin");
    assert_eq!(later.freeable_now_bytes, Some(0));
    assert!(later.flags.contains(&"uncharged"));
    // Clones, where the filesystem has clone ids.
    if env.fixtures().built("clones") && cfg!(target_os = "macos") {
        let member = facts("cases/clones/clone-1.img");
        assert_eq!(member.is_clone, Some(true));
        assert_eq!(member.clone_group_size, Some(3));
        assert_eq!(member.clone_members_outside, Some(2));
        let group = facts("cases/clones");
        assert_eq!(group.clone_members_outside, Some(0));
        assert_eq!(group.freeable_kind, Some("exact"));
    }
    assert!(index.failure().is_none());
}

#[test]
fn p2_qry_04_cache_rules_need_their_marker() {
    let env = TestEnv::new();
    let (root, index) = fixture(&env);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let facts = |rel: &str| {
        let id = resolve_in_index(&index, &root.join(rel)).unwrap();
        explain(&index, id, &q).unwrap()
    };
    let npm = facts("home/Projects/npm-app/node_modules");
    assert_eq!(npm.regenerable_by, Some("npm install"));
    let stray = facts("cases/no-marker/node_modules");
    assert_eq!(stray.regenerable_by, None);
    assert_eq!(stray.confidence, "medium");
    assert!(stray.evidence.iter().any(|e| e.contains("no marker")));
    let target = facts("home/Projects/rust-cli/target");
    assert_eq!(target.regenerable_by, Some("cargo build"));
    assert!(target.cachedir_tag);
}

#[test]
fn p2_qry_04_outside_a_repository_no_git_index_is_read() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/explain-tree");
    tree.file("a/b.txt", 10);
    let index = index_of(
        Path::new("/explain-tree"),
        |arena| {
            walk_with(&tree, tree.root_path(), &WalkOptions::default(), |e| {
                arena.push(e).unwrap();
            })
            .unwrap();
        },
        &env.tmp_dir(),
    );
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let before = git::index_reads();
    let id = resolve_in_index(&index, Path::new("/explain-tree/a/b.txt")).unwrap();
    let facts = explain(&index, id, &q).unwrap();
    assert!(facts.git.is_none());
    assert_eq!(
        git::index_reads(),
        before,
        "an index file was read outside a repository"
    );
}

#[test]
fn p2_qry_04_a_path_no_saved_scan_holds_is_stat_with_low_confidence() {
    let env = TestEnv::new();
    let file = env.tmp_dir().join("loose.txt");
    fs::write(&file, b"loose").unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let facts = explain_unindexed(&file, &q).unwrap();
    assert_eq!((facts.kind, facts.apparent_bytes), ("file", 5));
    assert_eq!(facts.confidence, "low");
    assert_eq!(facts.nlink, Some(1));
    assert_eq!(facts.freeable_kind, Some("upper_bound"));
    assert_eq!(facts.evidence, ["stat: no saved scan holds the path"]);
    assert!(explain_unindexed(&env.tmp_dir().join("absent"), &q).is_err());
}

/// P5-CLI-07A: a path nothing is at is `ScanNotFound`, saying so, and so
/// is one under a file; one a `stat` is denied is `PathUnreadable`, which
/// the binary answers `permission_denied`.
#[test]
fn p5_cli_07a_explain_unindexed_tells_a_denied_path_from_a_missing_one() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let tmp = fs::canonicalize(env.tmp_dir()).unwrap();
    let absent = tmp.join("absent");
    match explain_unindexed(&absent, &q) {
        Err(CoreError::ScanNotFound(message)) => {
            assert_eq!(message, format!("{} does not exist", absent.display()));
        }
        other => panic!("{:?}", other.map(|facts| facts.kind)),
    }
    fs::write(tmp.join("file"), b"").unwrap();
    let under_a_file = tmp.join("file/inside");
    match explain_unindexed(&under_a_file, &q) {
        Err(CoreError::ScanNotFound(message)) => {
            assert_eq!(
                message,
                format!("{} does not exist", under_a_file.display())
            );
        }
        other => panic!("{:?}", other.map(|facts| facts.kind)),
    }
    let locked = tmp.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("f"), b"f").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let as_root = fs::read_dir(&locked).is_ok();
    let denied = explain_unindexed(&locked.join("f"), &q);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if as_root {
        duscope_testkit::skip("running as root, the mode-000 directory is readable");
        return;
    }
    match denied {
        Err(CoreError::PathUnreadable { path, source }) => {
            assert_eq!(path, locked.join("f"));
            assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
        }
        other => panic!("{:?}", other.map(|facts| facts.kind)),
    }
    // EPERM reads as EACCES does, on both platforms: the same answer.
    for errno in [1, 13] {
        assert_eq!(
            std::io::Error::from_raw_os_error(errno).kind(),
            std::io::ErrorKind::PermissionDenied,
            "{errno}"
        );
    }
}

/// `path` as components.
fn components(path: &str) -> Vec<&[u8]> {
    path.split('/').map(str::as_bytes).collect()
}

#[test]
fn p2_qry_04_the_nearest_marker_chooses_the_rule() {
    let caches = Caches::vendored();
    // repo/build.gradle and repo/native/CMakeLists.txt: native/build is
    // cmake's, though gradle's rule comes first.
    let path = components("repo/native/build");
    let held =
        |k: usize, marker: &str| matches!((k, marker), (1, "build.gradle") | (2, "CMakeLists.txt"));
    let (rule, at) = caches.taking(&path, held, false).unwrap();
    assert_eq!(rule.regenerable_by.as_str(), "cmake --build");
    assert_eq!(at, Some(2));
    // A marker rule wins over the CACHEDIR.TAG rule after it.
    let path = components("p/target");
    let (rule, at) = caches
        .taking(&path, |k, m| k == 1 && m == "Cargo.toml", true)
        .unwrap();
    assert_eq!((rule.regenerable_by.as_str(), at), ("cargo build", Some(1)));
    let (rule, at) = caches.taking(&path, |_, _| false, true).unwrap();
    assert_eq!((rule.name.as_deref(), at), (None, None));
}

#[test]
fn p2_qry_04_a_marker_beyond_a_directory_of_the_rules_name_confirms_that_one() {
    let caches = Caches::vendored();
    // w/Cargo.toml, w/target/fixtures/cases/target: the outer target is
    // the cache, the inner one part of it.
    let path = components("w/target/fixtures/cases/target");
    let held = |k: usize, marker: &str| k == 1 && marker == "Cargo.toml";
    assert!(caches.taking(&path, held, false).is_none());
    let outer = components("w/target");
    assert!(caches.taking(&outer, held, false).is_some());
    // Another rule's name does not stop the search.
    let path = components("w/target/web/node_modules");
    let held = |k: usize, marker: &str| k == 1 && marker == "package.json";
    let (rule, at) = caches.taking(&path, held, false).unwrap();
    assert_eq!((rule.regenerable_by.as_str(), at), ("npm install", Some(1)));
}

#[test]
fn p5_walk_03_explain_on_a_dataless_file_reports_freeable_now_bytes_0() {
    // A cloud placeholder as the macOS provider reads one (logical size,
    // nothing allocated, flagged dataless): the mocked attributes, since no
    // runner has an evicted iCloud file to read.
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/cloud-tree");
    tree.dataless("Documents/report.pdf", 5 << 20)
        .file("Documents/notes.txt", 10_000)
        .file("Pictures/a.jpg", 20_000);
    let index = index_of(
        Path::new("/cloud-tree"),
        |arena| {
            walk_with(&tree, tree.root_path(), &WalkOptions::default(), |e| {
                arena.push(e).unwrap();
            })
            .unwrap();
        },
        &env.tmp_dir(),
    );
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let facts = |path: &str| {
        let id = resolve_in_index(&index, Path::new(path)).unwrap();
        explain(&index, id, &q).unwrap()
    };
    let placeholder = facts("/cloud-tree/Documents/report.pdf");
    assert_eq!(placeholder.apparent_bytes, 5 << 20);
    assert_eq!(placeholder.freeable_now_bytes, Some(0));
    assert_eq!(placeholder.freeable_kind, Some("exact"));
    assert!(placeholder.flags.contains(&"dataless"));
    assert!(
        placeholder
            .evidence
            .iter()
            .any(|e| e.starts_with("dataless:")),
        "{:?}",
        placeholder.evidence
    );
    // Its directory frees what is on the disk: the local file's blocks,
    // none of the placeholder's 5 MiB.
    let documents = facts("/cloud-tree/Documents");
    let notes = facts("/cloud-tree/Documents/notes.txt");
    assert_eq!(documents.freeable_now_bytes, notes.freeable_now_bytes);
    assert_eq!(notes.freeable_now_bytes, Some(12_288));
    // The tally a scan's warning and summary read.
    let dataless = crate::query::TreeView::dataless(&index, 0);
    assert_eq!((dataless.files, dataless.apparent), (1, 5 << 20));
    let pictures = facts("/cloud-tree/Pictures");
    assert!(!pictures.evidence.iter().any(|e| e.starts_with("dataless:")));
}

#[test]
fn p5_walk_02_clones_read_extents_where_the_scan_has_no_clone_ids() {
    use super::shared_extents;

    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("extents");
    fs::create_dir_all(root.join("dir")).unwrap();
    fs::write(root.join("dir/a.bin"), vec![1u8; 64 * 1024]).unwrap();
    fs::write(root.join("dir/b.bin"), vec![2u8; 16 * 1024]).unwrap();
    let mut arena = Arena::new(Attrs::Basic);
    walk(&root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    // A Linux scan: no clone ids.
    let mut scan = meta(&root);
    scan.clones_unavailable = true;
    let dir = env.tmp_dir().join("index");
    IndexWriter::write(&arena, &rollup, &scan, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &scan.scan_id)).unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    // What this system answers for a plain file: no map (macOS), a map
    // with nothing shared, or no map on this filesystem (tmpfs).
    let map = duscope_walk::extents(&root.join("dir/a.bin"));
    let facts = |rel: &str| {
        let path = root.join(rel);
        let id = resolve_in_index(&index, &path).unwrap();
        let mut facts = explain(&index, id, &q).unwrap();
        let before = facts.clone();
        shared_extents(Some(&index), id, &path, &mut facts).unwrap();
        (before, facts)
    };
    let (before, file) = facts("dir/a.bin");
    let (_, dir_facts) = facts("dir");
    let last = |f: &crate::envelope::Explain| f.evidence.last().cloned().unwrap_or_default();
    match map {
        Ok(None) => {
            assert_eq!(file.is_clone, None);
            assert!(last(&file).contains("reads no extent map"), "{file:?}");
        }
        Ok(Some(_)) => {
            assert_eq!(file.is_clone, Some(false), "nothing is shared");
            assert!(last(&file).starts_with("fiemap: 0 of 1 files"), "{file:?}");
            assert!(last(&dir_facts).starts_with("fiemap: 0 of 2 files"));
            // Nothing shared: what deleting frees stands.
            assert_eq!(
                (file.freeable_now_bytes, file.freeable_kind),
                (before.freeable_now_bytes, before.freeable_kind)
            );
            assert_eq!(dir_facts.freeable_kind, Some("exact"));
        }
        Err(_) => {
            assert!(last(&file).contains("extent map is not read"), "{file:?}");
            assert_eq!(file.freeable_kind, Some("upper_bound"));
        }
    }
    // The clone group's size and its members outside: the map never says.
    assert_eq!(
        (file.clone_group_size, file.clone_members_outside),
        (None, None)
    );

    // Where the scan recorded clone ids, their facts stand and nothing is
    // read.
    let mut apfs = meta(&root);
    apfs.clones_unavailable = false;
    apfs.scan_id = ScanId::new(b"explain-apfs", 1, [0; 8]);
    IndexWriter::write(&arena, &rollup, &apfs, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &apfs.scan_id)).unwrap();
    let path = root.join("dir/a.bin");
    let id = resolve_in_index(&index, &path).unwrap();
    let mut facts = explain(&index, id, &q).unwrap();
    let before = facts.clone();
    shared_extents(Some(&index), id, &path, &mut facts).unwrap();
    assert_eq!(facts, before);
}

#[test]
fn p5_walk_02_clones_read_nothing_through_a_link_put_in_after_the_scan() {
    use super::shared_extents;

    let env = TestEnv::new();
    let tmp = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = tmp.join("swapped");
    fs::create_dir_all(root.join("proj")).unwrap();
    fs::write(root.join("proj/a.bin"), vec![1u8; 16 * 1024]).unwrap();
    let mut arena = Arena::new(Attrs::Basic);
    walk(&root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let mut scan = meta(&root);
    scan.clones_unavailable = true;
    let dir = tmp.join("index");
    IndexWriter::write(&arena, &rollup, &scan, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &scan.scan_id)).unwrap();
    // Since the scan, the owner of `proj` has put a link to another
    // directory in its place, holding a file of the same name.
    let elsewhere = tmp.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("a.bin"), vec![2u8; 16 * 1024]).unwrap();
    fs::rename(root.join("proj"), tmp.join("proj-was")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.join("proj")).unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let id = resolve_in_index(&index, &root).unwrap();
    let mut facts = explain(&index, id, &q).unwrap();
    shared_extents(Some(&index), id, &root, &mut facts).unwrap();
    let last = facts.evidence.last().cloned().unwrap_or_default();
    if matches!(duscope_walk::extents(&elsewhere.join("a.bin")), Ok(None)) {
        // macOS reads no extent map.
        assert!(last.contains("reads no extent map"), "{facts:?}");
    } else {
        // The file the scan saw is not reached: not read through the link,
        // so not checked, and what deleting frees is an upper bound.
        assert!(last.starts_with("fiemap: 0 of 0 files"), "{last}");
        assert!(last.ends_with("; 1 could not be read"), "{last}");
        assert_eq!(facts.freeable_kind, Some("upper_bound"));
    }
}

/// An index of `tree`, a scan with no clone ids (a Linux scan's).
fn linux_index(env: &TestEnv, tree: &MemProvider) -> Index {
    linux_index_in(env, tree, "index", "")
}

/// An index of `tree`, a scan with no clone ids, written in the directory
/// `name` of the test's own and then changed by the statements `forge`.
fn linux_index_in(env: &TestEnv, tree: &MemProvider, name: &str, forge: &str) -> Index {
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(tree, tree.root_path(), &WalkOptions::default(), |e| {
        arena.push(e).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let mut scan = meta(tree.root_path());
    scan.clones_unavailable = true;
    let dir = env.tmp_dir().join(name);
    IndexWriter::write(&arena, &rollup, &scan, &dir).unwrap();
    let file = index_path(&dir, &scan.scan_id);
    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch(forge)
        .unwrap();
    Index::open(&file).unwrap()
}

#[test]
fn p5_sec_07_clones_hold_one_directory_path_and_one_name_at_a_time() {
    // A chain of 2,000 directories with 8-byte names and a file at each
    // level, from the writer: a list of every file's path held some 18 MB,
    // and each directory's path built from the root copied some 2,000,000
    // names.
    const LEVELS: usize = 2000;
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/chain");
    let mut rel = PathBuf::new();
    let mut listed = 0;
    for level in 0..LEVELS {
        rel.push(format!("d{level:07}"));
        let file = rel.join(format!("f{level:07}"));
        listed += tree.root_path().join(&file).as_os_str().len();
        tree.file(file, 1);
    }
    let deepest = tree
        .root_path()
        .join(&rel)
        .join(format!("f{:07}", LEVELS - 1));
    let index = linux_index(&env, &tree);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let root = tree.root_path().to_owned();
    let mut facts = explain(&index, 0, &q).unwrap();
    ROWS.set(0);
    PATH_BYTES.set(0);
    PATH_NAMES.set(0);
    // Each file is asked as its row is read, before the next one, by its
    // own path.
    let mut asked = 0;
    let mut dir = root.as_os_str().to_owned();
    super::shared_extents_by(Some(&index), 0, &root, &mut facts, |file| {
        assert_eq!(ROWS.get(), asked + 1, "{}", file.display());
        dir.push(format!("/d{asked:07}"));
        assert_eq!(file, Path::new(&dir).join(format!("f{asked:07}")));
        asked += 1;
        Err(std::io::ErrorKind::Unsupported.into())
    })
    .unwrap();
    assert_eq!(asked, LEVELS);
    // Counted, not timed: the read held at most the deepest directory's
    // path and one name, the deepest file's path, and copied each
    // directory's name once.
    let held = PATH_BYTES.get();
    let names = PATH_NAMES.get();
    eprintln!(
        "{LEVELS} levels: held at most {held} bytes of path at once (a list held {listed}); \
         copied {names} names"
    );
    assert_eq!(held, deepest.as_os_str().len());
    assert!(held < 20_000 && listed > 18_000_000, "{held} {listed}");
    assert!(
        names <= LEVELS,
        "{names} names copied for {LEVELS} directories"
    );
    assert_eq!(
        facts.evidence.last().map(String::as_str),
        Some(
            "fiemap: 0 of 0 files read now share 0 bytes of extents with other files or \
             snapshots (with which, the map does not say); 2000 on a filesystem whose extent \
             map is not read"
        )
    );
    // From the directory 1,000 levels down: its path, then each directory
    // under it, one name each.
    let start = root.join(rel.iter().take(1000).collect::<PathBuf>());
    let id = resolve_in_index(&index, &start).unwrap();
    PATH_NAMES.set(0);
    let mut level = 999;
    let mut dir = start.as_os_str().to_owned();
    let read = super::files_under(&index, id, |file, _| {
        if level > 999 {
            dir.push(format!("/d{level:07}"));
        }
        assert_eq!(file, Path::new(&dir).join(format!("f{level:07}")));
        level += 1;
        ControlFlow::Continue(())
    })
    .unwrap();
    assert!(read.is_continue());
    assert_eq!(level, LEVELS);
    let names = PATH_NAMES.get();
    eprintln!("from 1,000 levels down: copied {names} names");
    assert!(names <= 1000 + 1000, "{names} names copied");
}

#[test]
fn p5_sec_07_clones_read_one_row_where_the_system_reads_no_extent_map() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/no-map");
    for n in 0..5 {
        tree.file(format!("dir/f{n}"), 4096);
    }
    let index = linux_index(&env, &tree);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let dir = tree.root_path().join("dir");
    let id = resolve_in_index(&index, &dir).unwrap();
    let mut facts = explain(&index, id, &q).unwrap();
    ROWS.set(0);
    super::shared_extents(Some(&index), id, &dir, &mut facts).unwrap();
    let last = facts.evidence.last().cloned().unwrap_or_default();
    if matches!(duscope_walk::extents(&dir.join("f0")), Ok(None)) {
        // macOS: one row, then the answer that no map is read.
        assert_eq!(ROWS.get(), 1);
        assert_eq!(
            last,
            "clones: this system reads no extent map; the scan recorded no clone ids"
        );
    } else {
        // Linux: every row, each file asked (none is on the disk).
        assert_eq!(ROWS.get(), 5);
        assert!(last.ends_with("; 5 could not be read"), "{last}");
    }
}

/// What [`super::files_under`] answers for directory `id` of `index`: the
/// paths it handed on, then its refusal's message or `None`.
fn files_or_refusal(index: &Index, id: u32) -> (Vec<PathBuf>, Option<String>) {
    let mut handed = Vec::new();
    let read = super::files_under(index, id, |file, _| {
        handed.push(file.to_owned());
        ControlFlow::Continue(())
    });
    match read {
        Ok(read) => {
            assert!(read.is_continue());
            (handed, None)
        }
        Err(CoreError::IndexCorrupt { message, .. }) => (handed, Some(message)),
        Err(e) => panic!("{e:?}"),
    }
}

#[test]
fn p5_sec_07_clones_refuse_files_out_of_the_writers_order() {
    // A chain of 64 directories,
    // ids 0 to 63, the root first, and 300 files in the deepest, ids 64 to
    // 363, the last of them past the reader's first block of 256 ids.
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/alt");
    let mut deepest = PathBuf::from("/alt");
    for level in 1..64 {
        deepest.push(format!("d{level:02}"));
    }
    let paths: Vec<PathBuf> = (0..300).map(|n| deepest.join(format!("f{n:03}"))).collect();
    for path in &paths {
        tree.file(path.strip_prefix("/alt").unwrap(), 1);
    }
    let alt = |name: &str, forge: &str| linux_index_in(&env, &tree, name, forge);
    // As the writer lays them out: every file, by its path.
    let (handed, refused) = files_or_refusal(&alt("honest", ""), 0);
    assert_eq!(refused, None);
    assert_eq!(handed, paths);
    // Through `explain --clones`, as before.
    let index = alt("honest-explain", "");
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let mut facts = explain(&index, 0, &q).unwrap();
    super::shared_extents_by(Some(&index), 0, Path::new("/alt"), &mut facts, |_| {
        Err(std::io::ErrorKind::Unsupported.into())
    })
    .unwrap();
    assert_eq!(
        facts.evidence.last().map(String::as_str),
        Some(
            "fiemap: 0 of 0 files read now share 0 bytes of extents with other files or \
             snapshots (with which, the map does not say); 300 on a filesystem whose extent \
             map is not read"
        )
    );
    // `alt`: every second file in the directory above the deepest, whose
    // own files end at its own id. Refused at the first such row, 65, after
    // one file.
    let (handed, refused) = files_or_refusal(
        &alt(
            "alt",
            "UPDATE files SET parent_id = 62 WHERE (id - 64) % 2 = 1",
        ),
        0,
    );
    assert_eq!(handed, paths[..1]);
    assert_eq!(
        refused.as_deref(),
        Some("files row 65: it is a file past its parent's files_end, 62")
    );
    // `altroot`: every second file in the root.
    let (handed, refused) = files_or_refusal(
        &alt(
            "altroot",
            "UPDATE files SET parent_id = 0 WHERE (id - 64) % 2 = 1",
        ),
        0,
    );
    assert_eq!(handed, paths[..1]);
    assert_eq!(
        refused.as_deref(),
        Some("files row 65: it is a file past its parent's files_end, 0")
    );
    // `altroot` with the root's files_end forged to take them in: the
    // deepest directory, left for the root at row 65, does not come back.
    let (handed, refused) = files_or_refusal(
        &alt(
            "altroot-files-end",
            "UPDATE files SET parent_id = 0 WHERE (id - 64) % 2 = 1; \
             UPDATE dirs SET files_end = last_id WHERE id = 0",
        ),
        0,
    );
    assert_eq!(handed.len(), 2);
    assert_eq!(
        refused.as_deref(),
        Some("files row 66: its parent_id 63 names a directory the rows before it have left")
    );
    // A file whose directory lies outside the directory read, d01.
    let (handed, refused) = files_or_refusal(
        &alt("outside", "UPDATE files SET parent_id = 0 WHERE id = 67"),
        1,
    );
    assert_eq!(handed, paths[..3]);
    assert_eq!(
        refused.as_deref(),
        Some("files row 67: its parent_id 0 lies outside the subtree of entry 1, ids 1 to 363")
    );
    // A file whose directory comes after it, in a block of ids the reader
    // has not read; and in one it has, where the reader refuses it first.
    let (handed, refused) = files_or_refusal(
        &alt("after", "UPDATE files SET parent_id = 310 WHERE id = 300"),
        0,
    );
    assert_eq!(handed, paths[..236]);
    assert_eq!(
        refused.as_deref(),
        Some("files row 300: its parent_id 310 is not below its id")
    );
    let (handed, refused) = files_or_refusal(
        &alt(
            "after-read",
            "UPDATE files SET parent_id = 69 WHERE id = 67",
        ),
        0,
    );
    assert!(handed.is_empty());
    assert_eq!(
        refused.as_deref(),
        Some("files row 67: its parent_id 69 is not below its id")
    );
}

#[test]
fn p5_sec_07_clones_refuse_a_directory_under_one_the_rows_have_left() {
    // Ids: the root 0, a 1, a/a1 2, its file 3, b 4, its file 5, c 6, its
    // file 7; then c put under a/a1, whose files the rows have passed.
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/left");
    tree.file("a/a1/f", 1);
    tree.file("b/f", 1);
    tree.file("c/f", 1);
    let left = |name: &str, forge: &str| linux_index_in(&env, &tree, name, forge);
    let (handed, refused) = files_or_refusal(&left("honest", ""), 0);
    assert_eq!(refused, None);
    assert_eq!(
        handed,
        ["/left/a/a1/f", "/left/b/f", "/left/c/f"].map(PathBuf::from)
    );
    let (handed, refused) = files_or_refusal(
        &left("forged", "UPDATE dirs SET parent_id = 2 WHERE id = 6"),
        0,
    );
    assert_eq!(handed.len(), 2);
    assert_eq!(
        refused.as_deref(),
        Some(
            "files row 7: its parent_id 6 lies under dirs row 2, which the rows before it have left"
        )
    );
}

#[test]
fn p5_sec_07_clones_read_every_file_under_a_directory_with_no_files_of_its_own() {
    // x has no files of its own and holds two directories that have, b and
    // c, read from the root; the same shape lies under z, a start directory
    // other than the root, read from z. Ids: the root 0, x 1, x/b 2, its
    // file 3, x/c 4, its file 5, y 6, its file 7, z 8, z/x 9, z/x/b 10, its
    // file 11, z/x/c 12, its file 13, z/y 14, its file 15.
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/bare");
    for under in ["", "z/"] {
        tree.file(format!("{under}x/b/f"), 1);
        tree.file(format!("{under}x/c/f"), 1);
        tree.file(format!("{under}y/f"), 1);
    }
    let index = linux_index(&env, &tree);
    let (handed, refused) = files_or_refusal(&index, 0);
    assert_eq!(refused, None);
    assert_eq!(
        handed,
        [
            "/bare/x/b/f",
            "/bare/x/c/f",
            "/bare/y/f",
            "/bare/z/x/b/f",
            "/bare/z/x/c/f",
            "/bare/z/y/f",
        ]
        .map(PathBuf::from)
    );
    let z = resolve_in_index(&index, Path::new("/bare/z")).unwrap();
    assert_eq!(z, 8);
    let (handed, refused) = files_or_refusal(&index, z);
    assert_eq!(refused, None);
    assert_eq!(
        handed,
        ["/bare/z/x/b/f", "/bare/z/x/c/f", "/bare/z/y/f"].map(PathBuf::from)
    );
}

#[test]
fn p5_sec_07_clones_read_a_files_name_of_1_kib_and_refuse_one_past_it() {
    // Ids: the root 0, dir 1, its file 2.
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/names");
    tree.file("dir/a", 1);
    for (len, refused) in [(1024, false), (1025, true)] {
        let forge = format!(
            "UPDATE files SET name = x'{}' WHERE id = 2",
            "6e".repeat(len)
        );
        let index = linux_index_in(&env, &tree, &format!("names-{len}"), &forge);
        let (handed, message) = files_or_refusal(&index, 1);
        if refused {
            assert!(handed.is_empty());
            assert_eq!(
                message.as_deref(),
                Some("files row 2 holds a name of 1025 bytes, past the 1024 a name may hold")
            );
        } else {
            assert_eq!(message, None);
            assert_eq!(handed, [Path::new("/names/dir").join("n".repeat(1024))]);
        }
    }
}

/// A directory's path is read through the reader, which keeps the first
/// read it could not make: one stopped at a budget cut to the pages the
/// file holds, fewer than it claims, fails the clones `index_corrupt` with
/// the reader's message and its `budget_cut`, which chooses the hint for a
/// sparse or planted file. Test figures cut the budget to 8 pages, and a
/// check of the whole file spends it; the path of `a/b/c` then walks from
/// `c` to `b` beside it, a block of entries that the spent budget stops.
#[test]
fn p5_sec_07_clones_report_a_read_stopped_at_a_cut_budget_as_cut() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/cut");
    tree.file("a/b/c/f", 1);
    for d in 0..200u64 {
        for f in 0..250u64 {
            tree.file(format!("z/d{d}/f{f}.txt"), d * 250 + f);
        }
    }
    let file = small_index(&env.tmp_dir(), &tree, "000000000001", 0);
    let pages = fs::metadata(&file).unwrap().len() / 4096;
    let c = Index::open(&file)
        .unwrap()
        .lookup(["a", "b", "c"].map(str::as_bytes))
        .unwrap();
    let unmapped = Figures::new(1, Some(0));
    let index = Index::open_on(&file, Some(&unmapped)).unwrap();
    let spent = index.quick_check();
    assert!(
        matches!(
            spent,
            Err(CoreError::IndexCorrupt {
                budget_cut: true,
                ..
            })
        ),
        "{spent:?}"
    );
    assert_eq!(index.failure(), None);
    let mut handed = Vec::new();
    let read = super::files_under(&index, c, |file, _| {
        handed.push(file.to_owned());
        ControlFlow::Continue(())
    });
    match read {
        Err(CoreError::IndexCorrupt {
            message,
            budget_cut,
            ..
        }) => {
            assert_eq!(
                message,
                format!(
                    "a read ran past 1048576 steps, more than a file holding 8 pages needs: it \
                     claims {pages} pages, but its blocks on disk and the data it holds give 8"
                )
            );
            assert!(budget_cut, "the reader's cut, as its message says");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(handed, Vec::<PathBuf>::new());
}

/// An index of `tree` scanned with `app/cache` excluded, its excluded
/// directory given 4,096 bytes on disk of its own, as ext4 gives one (the
/// memory tree's directories hold none), and then changed by `forge`.
fn excluded_index(env: &TestEnv, tree: &MemProvider, name: &str, forge: &str) -> Index {
    let opts = WalkOptions {
        excludes: duscope_walk::glob::Set::new(
            [&globset::Glob::new("app/cache").unwrap()],
            duscope_walk::glob::Limits::Shell,
        )
        .unwrap(),
        ..WalkOptions::default()
    };
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(tree, tree.root_path(), &opts, |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let mut scan = meta(tree.root_path());
    scan.excluded_count = 1;
    let dir = env.tmp_dir().join(name);
    IndexWriter::write(&arena, &rollup, &scan, &dir).unwrap();
    let file = index_path(&dir, &scan.scan_id);
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch("UPDATE dirs SET allocated = 4096 WHERE flags & 3072 != 0")
        .unwrap();
    db.execute_batch(forge).unwrap();
    drop(db);
    Index::open(&file).unwrap()
}

#[test]
fn p5_core_17_deleting_a_directory_frees_the_excluded_ones_its_total_leaves_out() {
    // A directory's total leaves out the blocks of an excluded directory
    // under it, as `du --exclude` does; deleting it frees them all the same.
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/excluded-tree");
    tree.file("app/main.rs", 100).file("app/cache/blob", 50_000);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    // As this release writes it, and as an earlier one did: the excluded
    // directory's total its own size, counted in its parents' totals.
    let earlier = "UPDATE dirs SET cum_allocated = cum_allocated + 4096";
    for (name, forge, total) in [("now", "", 4096), ("earlier", earlier, 8192)] {
        let index = excluded_index(&env, &tree, name, forge);
        for path in ["/excluded-tree", "/excluded-tree/app"] {
            let id = resolve_in_index(&index, Path::new(path)).unwrap();
            let facts = explain(&index, id, &q).unwrap();
            assert_eq!(facts.allocated_bytes, total, "{name} {path}");
            // main.rs's 4,096 and the excluded directory's, once.
            assert_eq!(facts.freeable_now_bytes, Some(8192), "{name} {path}");
            assert_eq!(facts.freeable_kind, Some("exact"), "{name} {path}");
        }
    }
}

#[test]
fn p5_core_27_extents_on_a_link_says_why_nothing_was_read() {
    use super::shared_extents_by;

    let env = TestEnv::new();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let unread = |path: &Path| -> std::io::Result<Option<duscope_walk::Extents>> {
        panic!("{} is not a regular file, and was read", path.display())
    };
    let not_a_file = "clones: not a regular file, so no extent map was read";
    // A saved scan with no clone ids (a Linux scan's) that holds the link.
    let mut tree = MemProvider::new("/extents-tree");
    tree.file("d/f", 10).symlink("d/link", 5);
    let index = linux_index(&env, &tree);
    let path = Path::new("/extents-tree/d/link");
    let id = resolve_in_index(&index, path).unwrap();
    let mut facts = explain(&index, id, &q).unwrap();
    assert_eq!(facts.kind, "symlink");
    shared_extents_by(Some(&index), id, path, &mut facts, unread).unwrap();
    assert_eq!(facts.evidence.last().map(String::as_str), Some(not_a_file));
    // A link no saved scan holds.
    let tmp = fs::canonicalize(env.tmp_dir()).unwrap();
    let link = tmp.join("link");
    std::os::unix::fs::symlink("absent", &link).unwrap();
    let mut facts = explain_unindexed(&link, &q).unwrap();
    assert_eq!(facts.kind, "symlink");
    shared_extents_by(None, 0, &link, &mut facts, unread).unwrap();
    assert_eq!(facts.evidence.last().map(String::as_str), Some(not_a_file));
    // A directory no saved scan holds keeps its own line.
    let mut facts = explain_unindexed(&tmp, &q).unwrap();
    shared_extents_by(None, 0, &tmp, &mut facts, unread).unwrap();
    assert_eq!(
        facts.evidence.last().map(String::as_str),
        Some("clones: no saved scan lists the files under the path, so none was read")
    );
}

#[test]
fn p5_core_27_a_rule_without_its_marker_says_where_it_looks() {
    // A rule's marker may be in the directory's parent or further up
    // (`markers_in`): the line says it is not where the rule looks.
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/marker-tree");
    tree.file("stray/node_modules/x/index.js", 10);
    let index = linux_index(&env, &tree);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let id = resolve_in_index(&index, Path::new("/marker-tree/stray/node_modules")).unwrap();
    let facts = explain(&index, id, &q).unwrap();
    assert_eq!(facts.regenerable_by, None);
    assert!(
        facts.evidence.iter().any(|e| e
            == "caches.toml: node_modules names a cache rule, but no marker is where the rule looks"),
        "{:?}",
        facts.evidence
    );
}

#[test]
fn p5_core_27_a_sparse_entry_lowers_confidence_and_is_named() {
    // A repository whose sparse index keeps `b/` as one entry, and a file
    // written below it since.
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("sparse");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b/deep")).unwrap();
    fs::write(root.join("a/one.txt"), b"one").unwrap();
    fs::write(root.join("b/deep/untracked.txt"), b"later").unwrap();
    let mut index = b"DIRC\0\0\0\x02\0\0\0\x02".to_vec();
    for path in [&b"a/one.txt"[..], b"b/"] {
        let start = index.len();
        index.extend([0u8; 60]);
        index.extend(u16::try_from(path.len()).unwrap().to_be_bytes());
        index.extend(path);
        let len = index.len() - start;
        index.resize(start + ((len + 8) & !7), 0);
    }
    index.extend(b"sdir\0\0\0\0");
    index.extend([0u8; 20]);
    fs::write(root.join(".git/index"), index).unwrap();
    let mut arena = Arena::new(Attrs::Basic);
    walk(&root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let scan = meta(&root);
    let dir = env.tmp_dir().join("index");
    IndexWriter::write(&arena, &rollup, &scan, &dir).unwrap();
    let saved = Index::open(&index_path(&dir, &scan.scan_id)).unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let facts = |rel: &str| {
        let id = resolve_in_index(&saved, &root.join(rel)).unwrap();
        explain(&saved, id, &q).unwrap()
    };
    let named = format!(
        "git: {} is one entry of a sparse index, which lists none of the files below it",
        root.join("b").display()
    );
    for rel in ["b/deep", "b/deep/untracked.txt"] {
        let below = facts(rel);
        assert!(!below.git.as_ref().unwrap().tracked_inside, "{rel}");
        assert_eq!(below.confidence, "medium", "{rel}");
        assert!(
            below.evidence.contains(&named),
            "{rel}: {:?}",
            below.evidence
        );
    }
    // The entry itself holds tracked files, as git says.
    let entry = facts("b");
    assert!(entry.git.as_ref().unwrap().tracked_inside);
    assert_eq!(entry.confidence, "high");
    assert!(!entry.evidence.contains(&named));
    // A path no saved scan holds: low as ever, and the entry named.
    let loose = explain_unindexed(&root.join("b/deep/untracked.txt"), &q).unwrap();
    assert_eq!(loose.confidence, "low");
    assert!(loose.evidence.contains(&named), "{:?}", loose.evidence);
}
