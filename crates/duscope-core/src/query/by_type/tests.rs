//! P2-QRY-02: `by-type` from the index's own tables answers as the walk;
//! P2-QRY-09: so does a subtree's; P2-QRY-12: so does a scan with modes;
//! P5-CORE-18: so do the empty files among a class's examples; P5-CORE-31:
//! a read that a damaged page ends early fails, and the read of
//! `type_stats` holds no row past the one it adds.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::{Attrs, MemProvider, WalkOptions, walk, walk_with};
use proptest::prelude::*;

use super::{ByTypeQuery, Kept, from_index, index, keep_largest, largest_first, tally};
use crate::arena::Arena;
use crate::index::reader::range::tests::{ROOT, cut, dir_of, ended, lower, single, twice};
use crate::index::reader::tests::small_index;
use crate::index::writer::totals::{tree, written};
use crate::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use crate::query::{ArenaView, Filters, SizeKind, SortKey, Subtree, TreeView};
use crate::rollup::roll_up;
use crate::rules::{Class, Classes};

fn meta(root: &Path) -> ScanMeta {
    ScanMeta {
        scan_id: ScanId::new(b"by-type", 1, [0; 8]),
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

fn index_of(tree: &MemProvider, dir: &Path) -> Index {
    index_with(tree, dir, Attrs::Basic)
}

fn index_with(tree: &MemProvider, dir: &Path, attrs: Attrs) -> Index {
    let mut arena = Arena::new(attrs);
    let opts = WalkOptions {
        attrs,
        ..WalkOptions::default()
    };
    walk_with(tree, tree.root_path(), &opts, |e| {
        arena.push(e).unwrap();
    })
    .unwrap();
    saved(arena, tree.root_path(), dir)
}

/// The tree at `root` scanned with `attrs`, saved under `dir` and opened.
fn scanned(root: &Path, dir: &Path, attrs: Attrs) -> Index {
    let mut arena = Arena::new(attrs);
    let opts = WalkOptions {
        attrs,
        ..WalkOptions::default()
    };
    walk(root, &opts, |e| arena.push(e).unwrap()).unwrap();
    saved(arena, root, dir)
}

/// `arena`, a scan of `root`, saved under `dir` and opened.
fn saved(mut arena: Arena, root: &Path, dir: &Path) -> Index {
    let rollup = roll_up(&mut arena);
    let meta = meta(root);
    IndexWriter::write(&arena, &rollup, &meta, dir).unwrap();
    Index::open(&index_path(dir, &meta.scan_id)).unwrap()
}

/// The walk's tallies without the newest file's time, which the tables do
/// not hold and only `--sort mtime`, which walks, reads.
fn walked(view: &(impl TreeView + ?Sized), q: &ByTypeQuery<'_>) -> Vec<super::Tally> {
    let mut tallies = tally(view, q);
    for t in &mut tallies {
        t.newest_mtime_ns = 0;
    }
    tallies
}

fn query(classes: &Classes, examples: usize) -> ByTypeQuery<'_> {
    ByTypeQuery {
        classes,
        examples,
        filters: Filters::default(),
        limit: None,
        size: SizeKind::Allocated,
        sort: SortKey::Size,
        reverse: false,
    }
}

#[test]
fn p2_qry_02_by_type_from_the_tables_answers_as_the_walk() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/r");
    tree.file("photos/a.jpg", 900_000)
        .file("photos/b.JPG", 800_000)
        .file("photos/c.png", 700_000)
        .file("src/main.rs", 40_000)
        .file("src/lib.rs", 30_000)
        .file("notes.md", 9_000)
        .file("README", 5_000)
        .file("archive.tar.gz", 600_000)
        // Files under node_modules are code, whatever their extension;
        // so are those under a nested one, part of the outer.
        .file("app/node_modules/x/logo.png", 500_000)
        .file("app/node_modules/x/data.json", 200_000)
        .file("app/node_modules/y/node_modules/z/blob.bin", 100_000)
        .file("repo/.git/objects/ab/cdef", 300_000)
        .link("photos/again.jpg", "photos/a.jpg");
    let index = index_of(&tree, &env.tmp_dir());
    let classes = Classes::vendored();
    for examples in [0, 1, 3] {
        let q = query(&classes, examples);
        let fast = from_index(&index, &q).expect("the tables answer");
        assert_eq!(fast, walked(&index, &q), "examples {examples}");
    }
    // Apparent sizes: the walk.
    let apparent = ByTypeQuery {
        size: SizeKind::Apparent,
        ..query(&classes, 3)
    };
    assert!(from_index(&index, &apparent).is_none());
    assert!(index.failure().is_none());
}

#[test]
fn p2_qry_02_a_rule_above_the_root_classes_everything() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/w/node_modules/pkg");
    tree.file("a.png", 1_000).file("b.txt", 2_000);
    let index = index_of(&tree, &env.tmp_dir());
    let classes = Classes::vendored();
    let q = query(&classes, 2);
    let fast = from_index(&index, &q).expect("the tables answer");
    assert_eq!(fast, walked(&index, &q));
}

/// Every directory of `index` (the root included) read as a subtree
/// answers from the tables as the walk answers, for each count of examples.
/// Each verb names the file when it reports a failed read, so the read
/// keeps only what failed: kept with the file, it was printed twice.
#[test]
fn p2_qry_02_a_failed_read_is_kept_without_the_file() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/r");
    tree.file("photos/a.jpg", 900_000)
        .file("src/main.rs", 40_000);
    let file = index_of(&tree, &env.tmp_dir()).file().to_owned();
    // Sizes that are not integers, in a scan the test saved.
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch("UPDATE files SET apparent = 1.5, allocated = 2.5")
        .unwrap();
    drop(db);
    let named = file.display().to_string();
    let index = Index::open(&file).unwrap();
    assert!(from_index(&index, &query(&Classes::vendored(), 1)).is_none());
    let failure = index.failure().expect("by-type's read failed");
    assert!(failure.contains("allocated"), "{failure}");
    assert!(!failure.contains(&named), "{failure}");
    let index = Index::open(&file).unwrap();
    assert!(crate::query::ranked_files(&index, 0, 5, None).is_none());
    let failure = index.failure().expect("top --files's read failed");
    assert!(failure.contains("allocated"), "{failure}");
    assert!(!failure.contains(&named), "{failure}");
}

fn every_subtree_answers_as_the_walk(index: &Index, examples: &[usize]) -> Result<(), String> {
    let classes = Classes::vendored();
    for id in 0..index.len() {
        if !index.node(id).is_dir() {
            continue;
        }
        let sub = Subtree::new(index, id);
        for &n in examples {
            let q = query(&classes, n);
            let fast = from_index(&sub, &q).ok_or(format!("{id}: the tables did not answer"))?;
            let walk = walked(&sub, &q);
            if fast != walk {
                return Err(format!(
                    "{} (id {id}), examples {n}:\n tables {fast:?}\n walk   {walk:?}",
                    sub.root_path().display()
                ));
            }
        }
    }
    match index.failure() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[test]
fn p2_qry_09_every_subtree_answers_from_the_tables_as_the_walk() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/r");
    tree.file("photos/a.jpg", 900_000)
        .file("photos/b.JPG", 800_000)
        .file("photos/empty.png", 0)
        .file("src/main.rs", 40_000)
        .file("src/lib.rs", 40_000)
        .file("src/empty.rs", 0)
        .file("README", 5_000)
        .file("archive.tar.gz", 600_000)
        // A rule's directory, one inside it, and a subtree inside both,
        // whose rule is above its root.
        .file("app/node_modules/x/logo.png", 500_000)
        .file("app/node_modules/x/deep/data.json", 200_000)
        .file("app/node_modules/y/node_modules/z/blob.bin", 100_000)
        .file("app/Tool.app/Contents/MacOS/tool", 70_000)
        .file("app/Tool.app/Contents/Info.plist", 1_000)
        .file("repo/.git/objects/ab/cdef", 300_000)
        .dir("hollow/inner")
        // Symbolic links, classed by their own names.
        .link("photos/again.jpg", "photos/a.jpg")
        .link("src/logo-copy.png", "app/node_modules/x/logo.png");
    let index = index_of(&tree, &env.tmp_dir());
    every_subtree_answers_as_the_walk(&index, &[0, 1, 3, 10]).unwrap();
    // What the tables cannot answer walks, in a subtree as in the whole
    // scan: a filter, the newest file, apparent sizes. A scan with modes
    // answers from them too since P2-QRY-12.
    let classes = Classes::vendored();
    let sub = Subtree::new(&index, index.child_dirs(0)[0].0);
    let filtered = ByTypeQuery {
        filters: Filters {
            min_size: Some(1),
            ..Filters::default()
        },
        ..query(&classes, 3)
    };
    let newest = ByTypeQuery {
        sort: SortKey::Mtime,
        ..query(&classes, 3)
    };
    let apparent = ByTypeQuery {
        size: SizeKind::Apparent,
        ..query(&classes, 3)
    };
    for q in [filtered, newest, apparent] {
        assert!(from_index(&sub, &q).is_none(), "{q:?}");
    }
    let full = index_with(&tree, &env.tmp_dir().join("full"), Attrs::Full);
    let sub = Subtree::new(&full, full.child_dirs(0)[0].0);
    let q = query(&classes, 3);
    assert_eq!(from_index(&sub, &q), Some(walked(&sub, &q)));
}

/// The reference tree holds what a `MemProvider` cannot: hard links, whose
/// later links count nothing, and on APFS clones, whose uncharged members
/// count no allocated bytes.
#[test]
fn p2_qry_09_every_directory_of_the_fixture_tree_answers_as_the_walk() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let mut arena = Arena::new(Attrs::Basic);
    walk(&root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let index = saved(arena, &root, &env.tmp_dir());
    every_subtree_answers_as_the_walk(&index, &[3]).unwrap();
}

/// Builds under `root` files without an extension whose mode has an
/// execute bit (the owner's, the group's alone, the others' alone; an empty
/// one; a symbolic link, whose mode has them all; a copy, which APFS makes
/// a clone that counts no allocated bytes): outside every rule, under a
/// rule of another class, and under a rule of `binaries`; beside them files
/// without an extension and without the bit, and an executable with one;
/// and two later hard links of such files, one under a rule to a file
/// outside it and one outside to a file under it, which count nothing.
fn executables(root: &Path) {
    let file = |path: &str, size: usize, mode: u32| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![b'x'; size]).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    };
    file("README", 5_000, 0o644);
    file("run.sh", 3_000, 0o755);
    file("bin/tool", 90_000, 0o755);
    file("bin/group-only", 20_000, 0o610);
    file("bin/others-only", 10_000, 0o601);
    file("bin/empty-tool", 0, 0o755);
    file("bin/notes", 1_000, 0o644);
    symlink("tool", root.join("bin/tool-link")).unwrap();
    // `node_modules` is code and `*.app/Contents/MacOS` binaries.
    file("node_modules/pkg/cli", 70_000, 0o755);
    file("node_modules/pkg/LICENSE", 2_000, 0o644);
    file("Tool.app/Contents/MacOS/Tool", 50_000, 0o755);
    // Pre-order puts `bin` before `node_modules` before `zz`.
    fs::hard_link(
        root.join("bin/tool"),
        root.join("node_modules/pkg/tool-again"),
    )
    .unwrap();
    fs::create_dir_all(root.join("zz")).unwrap();
    fs::hard_link(root.join("node_modules/pkg/cli"), root.join("zz/cli-again")).unwrap();
    fs::copy(root.join("bin/tool"), root.join("zz/tool-copy")).unwrap();
}

#[test]
fn p2_qry_12_a_scan_with_modes_answers_from_the_tables_as_the_walk() {
    let env = TestEnv::new();
    let root = env.tmp_dir().join("tree");
    executables(&root);
    let scan = scanned(&root, &env.tmp_dir().join("full"), Attrs::Full);
    assert!(scan.full_attrs());
    // What the tables have to reproduce: the six files without an
    // extension and with an execute bit outside the rules are `binaries`
    // beside the app's, those under `node_modules` code, and the later
    // links count nothing.
    let classes = Classes::vendored();
    let walk = walked(&scan, &query(&classes, 10));
    let files = |class: Class| walk[index(class)].files;
    assert_eq!(
        [Class::Binaries, Class::Code, Class::Other].map(files),
        [7, 3, 2],
        "{walk:?}"
    );
    every_subtree_answers_as_the_walk(&scan, &[0, 1, 3, 10]).unwrap();
    // Without modes the same files are `other`, outside the rules, and
    // the tables answer as the walk there too.
    let basic = scanned(&root, &env.tmp_dir().join("basic"), Attrs::Basic);
    let walk = walked(&basic, &query(&classes, 10));
    let files = |class: Class| walk[index(class)].files;
    assert_eq!(
        [Class::Binaries, Class::Code, Class::Other].map(files),
        [1, 3, 8],
        "{walk:?}"
    );
    every_subtree_answers_as_the_walk(&basic, &[0, 3]).unwrap();
}

/// The reference tree scanned with modes: its executables without an
/// extension lie outside every rule (`tool`, a cargo and a cmake build's
/// binaries), under a rule of `binaries` (an app's, a framework's, one in
/// `DerivedData`) and under one of code (`node_modules/.bin`'s link).
#[test]
fn p2_qry_12_every_directory_of_the_fixture_tree_with_modes_answers_as_the_walk() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let full = scanned(&root, &env.tmp_dir().join("full"), Attrs::Full);
    let basic = scanned(&root, &env.tmp_dir().join("basic"), Attrs::Basic);
    let classes = Classes::vendored();
    let binaries = |scan: &Index| walked(scan, &query(&classes, 0))[index(Class::Binaries)].files;
    assert!(binaries(&full) > binaries(&basic));
    every_subtree_answers_as_the_walk(&full, &[3]).unwrap();
}

/// A copy of the file `index` reads, beside it as `name`, changed by `sql`
/// through a connection that may write anything, and opened as a saved
/// scan.
fn changed(index: &Index, name: &str, sql: &str) -> Index {
    let copy = index.file().with_file_name(format!("{name}.db"));
    fs::copy(index.file(), &copy).unwrap();
    let db = rusqlite::Connection::open(&copy).unwrap();
    db.execute_batch(sql).unwrap();
    drop(db);
    Index::open(&copy).unwrap()
}

/// On a file whose size index the queries cannot name (none, a partial
/// one, one on another column), `by-type` answers from the tables as on
/// the file duscope wrote, and as the walk, in every subtree: each class's
/// largest files, ties by id, come from a pass over `files` in the size
/// index's order. With and without modes, and with ties within and across
/// classes.
#[test]
fn p2_qry_10_by_type_answers_from_the_tables_without_the_size_index() {
    let env = TestEnv::new();
    let root = env.tmp_dir().join("tree");
    executables(&root);
    let mut ties = MemProvider::new("/r");
    ties.file("photos/a.jpg", 900_000)
        .file("photos/b.jpg", 900_000)
        .file("photos/c.png", 900_000)
        .file("app/node_modules/x/logo.png", 900_000)
        .file("src/main.rs", 40_000)
        .file("src/lib.rs", 40_000)
        .file("src/mod.rs", 40_000)
        .file("notes.md", 9_000)
        .file("README", 9_000)
        .link("photos/again.jpg", "photos/a.jpg");
    let classes = Classes::vendored();
    for (what, index) in [
        (
            "modes",
            scanned(&root, &env.tmp_dir().join("full"), Attrs::Full),
        ),
        (
            "basic",
            scanned(&root, &env.tmp_dir().join("basic"), Attrs::Basic),
        ),
        ("ties", index_of(&ties, &env.tmp_dir().join("ties"))),
    ] {
        for (name, sql) in [
            ("dropped", "DROP INDEX files_allocated;"),
            (
                "partial",
                "DROP INDEX files_allocated; \
                 CREATE INDEX files_allocated ON files (allocated DESC) WHERE allocated > 0;",
            ),
            (
                "on-apparent",
                "DROP INDEX files_allocated; \
                 CREATE INDEX files_allocated ON files (apparent DESC);",
            ),
        ] {
            let bare = changed(&index, name, sql);
            for examples in [0, 1, 2, 3, 10] {
                let q = query(&classes, examples);
                let want = from_index(&index, &q).expect("the tables answer");
                assert_eq!(
                    from_index(&bare, &q),
                    Some(want),
                    "{what}, {name}, {examples}"
                );
            }
            every_subtree_answers_as_the_walk(&bare, &[0, 1, 3, 10])
                .unwrap_or_else(|e| panic!("{what}, {name}: {e}"));
            assert!(!bare.size_index(), "{what}, {name}");
        }
        assert!(index.failure().is_none(), "{what}: {:?}", index.failure());
    }
}

/// The examples of class `class` in `by-type`'s page of `view`: each
/// one's name and bytes on disk, in the page's order.
fn examples_of(
    view: &(impl TreeView + ?Sized),
    q: &ByTypeQuery<'_>,
    class: Class,
) -> Vec<(String, u64)> {
    super::by_type(view, q)
        .entries
        .into_iter()
        .find(|entry| entry.class == class.as_str())
        .map(|entry| {
            entry
                .largest
                .into_iter()
                .map(|example| (example.name, example.allocated_bytes))
                .collect()
        })
        .unwrap_or_default()
}

/// What differs where `by-type` of the tree `picks` makes, from the scan
/// and from its saved scan (written under a directory named `what`), names
/// class `class`'s examples: for each count of examples in `wants`, the
/// examples named other than as it gives them (each one's name and bytes
/// on disk), and a saved scan's tables that answer otherwise than its walk.
fn examples_differ(
    env: &TestEnv,
    what: &str,
    picks: &[(u16, u8, u16, u8)],
    class: Class,
    wants: &[(usize, &[(&str, u64)])],
) -> Vec<String> {
    let classes = Classes::vendored();
    let (arena, rollup, file) = written(&tree(picks), 0, &env.tmp_dir().join(what));
    let scan = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
    let index = Index::open(&file).unwrap();
    let mut wrong = Vec::new();
    for &(examples, want) in wants {
        let q = query(&classes, examples);
        let want: Vec<(String, u64)> = want
            .iter()
            .map(|&(name, bytes)| (name.to_owned(), bytes))
            .collect();
        for (who, view) in [
            ("the scan", &scan as &dyn TreeView),
            ("the saved scan", &index),
        ] {
            let named = examples_of(view, &q, class);
            if named != want {
                wrong.push(format!("{what}, {examples}: {who} names {named:?}"));
            }
        }
        // The saved scan answers from its tables, not by walking.
        if from_index(&index, &q) != Some(walked(&index, &q)) {
            wrong.push(format!("{what}, {examples}: the tables answer otherwise"));
        }
    }
    assert!(index.failure().is_none(), "{what}: {:?}", index.failure());
    wrong
}

/// A class the charged files fill though some of them count no bytes: an
/// uncharged clone member, which counts none either whatever its own bytes
/// on disk, ranks among those empty files by id, as the walk ranks it, so a
/// saved scan names the same examples as the scan. In each tree below the
/// member's id is smaller than that of an empty file the pass down the
/// charged files keeps. Every file lies in the root, whose files take ids
/// in name order.
#[test]
fn p5_core_18_an_uncharged_file_ranks_by_id_among_a_full_classs_empty_files() {
    let env = TestEnv::new();
    // (pick, what, size, group), as `tree` reads them. Files without an
    // extension, `other`: b-0 the charged member of a clone group, b-1 a
    // plain file, b-2 the group's uncharged member, b-3 a symbolic link,
    // which counts no bytes. At three examples the pass fills the class
    // with its every charged file, b-3 last.
    let other = [(0, 9, 1, 2), (0, 5, 1, 2), (0, 9, 1, 2), (0, 7, 176, 2)];
    let mut wrong = examples_differ(
        &env,
        "other",
        &other,
        Class::Other,
        &[
            (2, &[("b-0", 512), ("b-1", 512)]),
            (3, &[("b-0", 512), ("b-1", 512), ("b-2", 512)]),
            (4, &[("b-0", 512), ("b-1", 512), ("b-2", 512), ("b-3", 0)]),
        ],
    );
    // `.bin` files, `binaries`: a-1 the charged member of a clone group,
    // the sockets b-0, e-3 and e-4, which count no bytes, and c-2 the
    // group's uncharged member, with 1,024 bytes of its own on disk. At
    // three and four examples the pass fills the class with e-3 last, or
    // e-4.
    let bin = [
        (0, 7, 1, 1),
        (0, 9, 1000, 1),
        (0, 9, 1002, 1),
        (0, 7, 4, 1),
        (0, 7, 9, 1),
    ];
    let (a, b, c, e3, e4) = (
        ("a-1.bin", 1024),
        ("b-0.bin", 0),
        ("c-2.bin", 1024),
        ("e-3.bin", 0),
        ("e-4.bin", 0),
    );
    wrong.extend(examples_differ(
        &env,
        "bin",
        &bin,
        Class::Binaries,
        &[
            (2, &[a, b]),
            (3, &[a, b, c]),
            (4, &[a, b, c, e3]),
            (5, &[a, b, c, e3, e4]),
        ],
    ));
    assert_eq!(wrong, Vec::<String>::new());
}

/// A tree with one entry per pick: a path of directories from a set that
/// holds the rules' names, then a file named from a set of extensions with
/// a size from a set that holds 0, or a symbolic link to an earlier file.
fn tree_from(picks: &[(Vec<u8>, u8, u8, u8)]) -> MemProvider {
    const DIRS: [&str; 8] = [
        "a",
        "b",
        "node_modules",
        ".git",
        "objects",
        "x.framework",
        "DerivedData",
        "c",
    ];
    const FILES: [&str; 8] = [
        "f.png", "g.TXT", "README", "h.tar.gz", "i.json", "j.bin", ".hidden", "k.rs",
    ];
    const SIZES: [u64; 5] = [0, 1, 4_096, 5_000, 900_000];
    let mut tree = MemProvider::new("/p");
    let mut files: Vec<String> = Vec::new();
    for (i, (dirs, file, size, link)) in picks.iter().enumerate() {
        let mut path: Vec<&str> = dirs
            .iter()
            .map(|&d| DIRS[usize::from(d) % DIRS.len()])
            .collect();
        let name = format!("{i}{}", FILES[usize::from(*file) % FILES.len()]);
        path.push(&name);
        let path = path.join("/");
        // Now and then a symbolic link to an earlier file instead of a file.
        if *link < 32 && !files.is_empty() {
            let target = files[usize::from(*link) % files.len()].clone();
            tree.link(&path, &target);
        } else {
            tree.file(&path, SIZES[usize::from(*size) % SIZES.len()]);
            files.push(path);
        }
    }
    tree
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn p2_qry_09_subtrees_of_random_trees_answer_as_the_walk(
        picks in prop::collection::vec(
            (prop::collection::vec(any::<u8>(), 0..4), any::<u8>(), any::<u8>(), any::<u8>()),
            1..40,
        ),
    ) {
        let env = TestEnv::new();
        let index = index_of(&tree_from(&picks), &env.tmp_dir());
        prop_assert_eq!(every_subtree_answers_as_the_walk(&index, &[0, 2]), Ok(()));
    }

    /// Scanned with modes, a `MemProvider`'s symbolic links have every
    /// execute bit, so a link named `<n>README` is `binaries` outside the
    /// rules.
    #[test]
    fn p2_qry_12_subtrees_of_random_scans_with_modes_answer_as_the_walk(
        picks in prop::collection::vec(
            (prop::collection::vec(any::<u8>(), 0..4), any::<u8>(), any::<u8>(), any::<u8>()),
            1..40,
        ),
    ) {
        let env = TestEnv::new();
        let index = index_with(&tree_from(&picks), &env.tmp_dir(), Attrs::Full);
        prop_assert_eq!(every_subtree_answers_as_the_walk(&index, &[0, 2]), Ok(()));
    }
}

/// The sorted list `keep_largest` kept before it kept a heap: each file
/// inserted at its place, bytes down, then ids up, and the list cut to
/// `examples`.
fn kept_in_a_sorted_list(files: &[(u64, u32)], examples: usize) -> Vec<(u64, u32)> {
    let mut largest: Vec<(u64, u32)> = Vec::new();
    if examples == 0 {
        return largest;
    }
    for &(size, id) in files {
        let at = largest.partition_point(|&(s, other)| s > size || (s == size && other < id));
        if at < examples {
            largest.insert(at, (size, id));
            largest.truncate(examples);
        }
    }
    largest
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// A class's examples kept in a heap are the ones a sorted list kept,
    /// in the same order, ties of size included (sizes from a few values,
    /// so most files tie), whatever order the files come in.
    #[test]
    fn p2_qry_09_the_examples_kept_are_the_sorted_lists(
        sizes in prop::collection::vec(0u64..6, 0..300),
        order in prop::collection::vec(any::<u32>(), 300),
        examples in 0usize..40,
    ) {
        let mut files: Vec<(u64, u32)> = sizes
            .iter()
            .enumerate()
            .map(|(id, &size)| (size * 4096, u32::try_from(id).unwrap()))
            .collect();
        files.sort_by_key(|&(_, id)| order[id as usize]);
        let mut kept = Kept::new();
        for &(size, id) in &files {
            keep_largest(&mut kept, examples, size, id);
        }
        prop_assert_eq!(largest_first(kept), kept_in_a_sorted_list(&files, examples));
    }
}

/// P5-CORE-31: a saved scan under `dir` whose ids take many pages: [`ROOT`]
/// holds `top.png`, then `app/node_modules`, 600 files with long names of
/// three extensions, then `big`, 600 more.
fn many_pages(dir: &Path) -> PathBuf {
    let mut tree = MemProvider::new(ROOT);
    tree.file("top.png", 7_000);
    for under in ["app/node_modules", "big"] {
        for f in 0..600_u64 {
            let ext = ["png", "rs", "txt"][usize::try_from(f % 3).unwrap()];
            tree.file(
                format!("{under}/a-file-with-a-long-name-{f:04}.{ext}"),
                1_000 + f,
            );
        }
    }
    small_index(dir, &tree, "abcdef012345", 1)
}

/// by-type of a directory whose read of `files` a damaged page ends early
/// fails `IndexCorrupt`, its figures those of the ids before the first it
/// did not reach, where it answered from the files before it.
#[test]
fn p5_core_31_by_type_of_a_directory_cut_short_fails() {
    let env = TestEnv::new();
    let file = many_pages(&env.tmp_dir().join("saved"));
    let index = Index::open(&file).unwrap();
    let (big, last) = dir_of(&index, "big");
    drop(index);
    // Past the block of ids the view's root is read from.
    let first = cut(&file, "files", big + 300, last - 1);
    let classes = Classes::vendored();
    for examples in [0, 2] {
        let index = Index::open(&file).unwrap();
        assert_eq!(
            from_index(&Subtree::new(&index, big), &query(&classes, examples)),
            None
        );
        let failure = index.failure().expect("the read failed");
        assert!(failure.contains(&ended(big, last, first - 1)), "{failure}");
    }
}

/// by-type of the whole scan whose read of a rule's directory's files a
/// damaged page ends early fails, where it moved part of them to the
/// rule's class.
#[test]
fn p5_core_31_by_type_of_the_scan_with_a_rule_range_cut_short_fails() {
    let env = TestEnv::new();
    let file = many_pages(&env.tmp_dir().join("saved"));
    let index = Index::open(&file).unwrap();
    let (modules, last) = dir_of(&index, "node_modules");
    drop(index);
    let first = cut(&file, "files", modules + 300, last - 1);
    let index = Index::open(&file).unwrap();
    assert_eq!(from_index(&index, &query(&Classes::vendored(), 0)), None);
    let failure = index.failure().expect("the read failed");
    assert!(
        failure.contains(&ended(modules, last, first - 1)),
        "{failure}"
    );
}

/// by-type of the whole scan whose read of `dirs` a damaged page ends
/// early, before a directory a rule matches, fails, where it left the
/// rule's files in the classes of their extensions.
#[test]
fn p5_core_31_by_type_of_the_scan_with_its_directories_cut_short_fails() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new(ROOT);
    for d in 0..300 {
        tree.file(format!("d{d:03}/x.png"), 1_000);
    }
    tree.file("d299/node_modules/y.png", 5_000);
    let file = small_index(&env.tmp_dir().join("saved"), &tree, "abcdef012345", 1);
    let first = cut(&file, "dirs", 300, 500);
    let index = Index::open(&file).unwrap();
    assert_eq!(from_index(&index, &query(&Classes::vendored(), 0)), None);
    let failure = index.failure().expect("the read failed");
    assert!(failure.contains(&format!("has id {first},")), "{failure}");
}

/// by-type of a directory, and of the scan through a rule's directory,
/// whose read of `files` a damaged key or page leads astray but does not
/// end, fails `IndexCorrupt`, where it counted the wrong rows: a row whose
/// key reads below the range, which the read gives in place of its own id,
/// or a leaf given twice in place of the next.
#[test]
fn p5_core_31_by_type_of_a_read_led_astray_fails() {
    let env = TestEnv::new();
    let classes = Classes::vendored();
    for (name, whole) in [("big", false), ("node_modules", true)] {
        for led in ["below", "twice"] {
            let file = many_pages(&env.tmp_dir().join(format!("{name}-{led}")));
            let index = Index::open(&file).unwrap();
            let (first, last) = dir_of(&index, name);
            drop(index);
            let range = (first + 300, last - 1);
            let read = if led == "below" {
                lower(&file, "files", range, 1);
                format!(
                    "a read of them gave {} rows of ids 1 to {last} ",
                    last - first + 1
                )
            } else {
                twice(&file, "files", range);
                "a read of them gave ".to_owned()
            };
            let index = Index::open(&file).unwrap();
            let q = query(&classes, 0);
            let answer = if whole {
                from_index(&index, &q)
            } else {
                from_index(&Subtree::new(&index, first), &q)
            };
            assert_eq!(answer, None, "{name} {led}");
            let failure = index.failure().expect("the read failed");
            let what = format!("from id {first} to {last} are not each id once: {read}");
            assert!(failure.contains(&what), "{name} {led}: {failure}");
        }
    }
}

/// The scans the damage tests take, whole, answer as the walk: the scan,
/// each directory, a directory of one file, an empty one, a view of one
/// file, and a scan of a single file.
#[test]
fn p5_core_31_by_type_of_an_honest_scan_answers_as_the_walk() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new(ROOT);
    tree.file("one/x.rs", 10).dir("none");
    let mut index = Index::open(&many_pages(&env.tmp_dir().join("saved"))).unwrap();
    let small = small_index(&env.tmp_dir().join("small"), &tree, "abcdef012345", 1);
    let single = single(&env.tmp_dir().join("single"));
    let classes = Classes::vendored();
    for file in [small, single] {
        assert_eq!(every_subtree_answers_as_the_walk(&index, &[0, 2]), Ok(()));
        for id in 0..index.len() {
            let sub = Subtree::new(&index, id);
            let q = query(&classes, 1);
            assert_eq!(from_index(&sub, &q), Some(walked(&sub, &q)), "{id}");
        }
        assert_eq!(index.failure(), None);
        index = Index::open(&file).unwrap();
    }
    assert_eq!(index.len(), 1);
    let q = query(&classes, 1);
    assert_eq!(from_index(&index, &q), Some(walked(&index, &q)));
    assert_eq!(index.failure(), None);
}

/// The variable naming the saved scan the child process of
/// [`p5_core_31_by_type_of_type_stats_that_repeat_a_row_holds_no_row`]
/// reads.
const REPEATED_INDEX: &str = "DUSCOPE_TEST_BY_TYPE_REPEATED_INDEX";

/// Rewrites the saved scan `file` so that its `type_stats` b-tree gives one
/// row, its extension `ext_len` bytes of `a`, `(fanout + 1) ^ levels`
/// times to a read of the whole table: the table's root page, and
/// `levels - 1` interior pages appended after it, each point every child at
/// the next, the last at one leaf, appended too. `SQLite` checks no order of
/// keys on a read of a whole table. The rest of the file is as written.
fn repeat_type_stats(file: &Path, ext_len: usize, fanout: u16, levels: u32) {
    fn varint(mut value: u64) -> Vec<u8> {
        let mut bytes = vec![u8::try_from(value & 0x7f).unwrap()];
        value >>= 7;
        while value > 0 {
            bytes.insert(0, u8::try_from(value & 0x7f).unwrap() | 0x80);
            value >>= 7;
        }
        bytes
    }
    let root: u32 = rusqlite::Connection::open(file)
        .unwrap()
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = 'type_stats'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut bytes = fs::read(file).unwrap();
    let size = match u16::from_be_bytes([bytes[16], bytes[17]]) {
        1 => 65_536,
        size => usize::from(size),
    };
    assert_eq!(bytes[20], 0, "reserved bytes a page");
    let count = u32::from_be_bytes(bytes[28..32].try_into().unwrap());
    assert_eq!(bytes.len(), usize::try_from(count).unwrap() * size);
    // The root, then the appended interior pages, then the leaf.
    let chain: Vec<u32> = std::iter::once(root)
        .chain(count + 1..count + levels)
        .collect();
    let leaf = count + levels;
    bytes.resize(usize::try_from(leaf).unwrap() * size, 0);
    for (k, &page) in chain.iter().enumerate() {
        let child = chain.get(k + 1).copied().unwrap_or(leaf);
        let at = usize::try_from(page - 1).unwrap() * size;
        let cells: Vec<Vec<u8>> = (1..=u64::from(fanout))
            .map(|key| [child.to_be_bytes().to_vec(), varint(key)].concat())
            .collect();
        let start = size - cells.iter().map(Vec::len).sum::<usize>();
        assert!(
            12 + 2 * usize::from(fanout) <= start,
            "a fanout past the page"
        );
        let page_bytes = &mut bytes[at..at + size];
        page_bytes.fill(0);
        page_bytes[0] = 0x05;
        page_bytes[3..5].copy_from_slice(&fanout.to_be_bytes());
        page_bytes[5..7].copy_from_slice(&u16::try_from(start).unwrap().to_be_bytes());
        page_bytes[8..12].copy_from_slice(&child.to_be_bytes());
        let mut offset = start;
        for (c, cell) in cells.iter().enumerate() {
            page_bytes[offset..offset + cell.len()].copy_from_slice(cell);
            let pointer = 12 + 2 * c;
            page_bytes[pointer..pointer + 2]
                .copy_from_slice(&u16::try_from(offset).unwrap().to_be_bytes());
            offset += cell.len();
        }
    }
    // One row: ext as text, then n, allocated and apparent, each 1.
    let serial = u64::try_from(ext_len * 2 + 13).unwrap();
    let header = [varint(serial), vec![1, 1, 1]].concat();
    let record = [
        varint(u64::try_from(header.len() + 1).unwrap()),
        header,
        vec![b'a'; ext_len],
        vec![1, 1, 1],
    ]
    .concat();
    let cell = [
        varint(u64::try_from(record.len()).unwrap()),
        varint(1),
        record,
    ]
    .concat();
    let at = usize::try_from(leaf - 1).unwrap() * size;
    let start = size - cell.len();
    let page_bytes = &mut bytes[at..at + size];
    page_bytes[0] = 0x0d;
    page_bytes[3..5].copy_from_slice(&1u16.to_be_bytes());
    page_bytes[5..7].copy_from_slice(&u16::try_from(start).unwrap().to_be_bytes());
    page_bytes[8..10].copy_from_slice(&u16::try_from(start).unwrap().to_be_bytes());
    page_bytes[start..].copy_from_slice(&cell);
    // The page count, and the change counter it is valid for.
    bytes[28..32].copy_from_slice(&leaf.to_be_bytes());
    bytes.copy_within(24..28, 92);
    fs::write(file, bytes).unwrap();
}

/// by-type of the whole scan reads `type_stats` in one pass that holds no
/// row past the one it adds, and holds the rows' keys to rise: a saved
/// scan whose `type_stats` pages lead back to one row of a 1,000-byte
/// extension, 64 million times, fails `IndexCorrupt` at the row's second
/// time, and its child process's peak grows by less than 16 MiB, where
/// keeping each row it read took hundreds of MiB.
#[test]
fn p5_core_31_by_type_of_type_stats_that_repeat_a_row_holds_no_row() {
    if duscope_walk::peak_resident().is_none() {
        duscope_testkit::skip("this platform does not say how much memory a process held");
        return;
    }
    let env = TestEnv::new();
    let file = many_pages(&env.tmp_dir().join("saved"));
    repeat_type_stats(&file, 1_000, 400, 3);
    let child = "query::by_type::tests::p5_core_31_by_type_of_repeated_type_stats_in_a_child";
    let out = env
        .command(std::env::current_exe().unwrap())
        .args(["--exact", child, "--ignored", "--test-threads", "1"])
        .env(REPEATED_INDEX, &file)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("1 passed"),
        "the child did not run: {stdout}"
    );
}

#[test]
#[ignore = "run in a child process by p5_core_31_by_type_of_type_stats_that_repeat_a_row_holds_no_row"]
fn p5_core_31_by_type_of_repeated_type_stats_in_a_child() {
    // `--ignored` runs (the platform job) reach it without its parent.
    let Some(file) = std::env::var_os(REPEATED_INDEX).map(PathBuf::from) else {
        return;
    };
    let index = Index::open(&file).unwrap();
    let before = duscope_walk::peak_resident().unwrap();
    assert_eq!(from_index(&index, &query(&Classes::vendored(), 0)), None);
    let grew = duscope_walk::peak_resident()
        .unwrap()
        .saturating_sub(before);
    let failure = index.failure().expect("the read failed");
    assert!(
        grew < 16 << 20,
        "by-type raised the peak by {grew} bytes: {failure}"
    );
    assert!(
        failure
            .contains("type_stats: a read of the whole table in key order gave the key 1 after 1"),
        "{failure}"
    );
}

/// by-type of the whole scan takes the walk where `type_stats`' sizes add
/// up past 2^63 - 1, or one is negative, as the rows' sums would not hold
/// them; read whole, it answers from the table.
#[test]
fn p5_core_31_by_type_takes_the_walk_where_type_stats_sizes_pass_2_63() {
    let env = TestEnv::new();
    let file = many_pages(&env.tmp_dir().join("saved"));
    let classes = Classes::vendored();
    let q = query(&classes, 0);
    let index = Index::open(&file).unwrap();
    assert_eq!(from_index(&index, &q), Some(walked(&index, &q)));
    drop(index);
    for (case, change) in [
        (
            "past",
            "UPDATE type_stats SET allocated = 4611686018427387904",
        ),
        (
            "negative",
            "UPDATE type_stats SET apparent = -1 WHERE ext = 'rs'",
        ),
    ] {
        let copy = env.tmp_dir().join(format!("{case}.db"));
        fs::copy(&file, &copy).unwrap();
        rusqlite::Connection::open(&copy)
            .unwrap()
            .execute(change, [])
            .unwrap();
        let index = Index::open(&copy).unwrap();
        assert_eq!(from_index(&index, &q), None, "{case}");
        assert_eq!(index.failure(), None, "{case}");
    }
}
