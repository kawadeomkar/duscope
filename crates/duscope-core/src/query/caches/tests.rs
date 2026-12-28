//! P2-QRY-05: `caches` on trees in memory; the fixture projects and
//! `CACHEDIR.TAG` are in the binary's goldens. P2-QRY-11: a saved scan,
//! read sparsely, answers as the arena.

use std::fs;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::{Attrs, MemProvider, WalkOptions, walk, walk_with};
use proptest::prelude::*;
use rusqlite::Connection;

use super::{CachesQuery, Entries, caches, joined_cmp, looked_for, projects, rule_markers};
use crate::arena::Arena;
use crate::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use crate::query::tests::{
    BROOM, Beside, CHAIN_ROOT, DEEP, DEEP_GROWTH, NamesRead, SIDED, chain_entry, chains, grown,
    in_a_child, measurable, measuring, opened, sided_bound, sided_path, sided_tree, written,
};
use crate::query::{ArenaView, Filters, SizeKind, SortKey, Subtree, TreeView};
use crate::rollup::{RollUp, roll_up};
use crate::rules::{Caches, Confirm};

const MIB: u64 = 1 << 20;

fn scan(tree: &MemProvider) -> (Arena, RollUp) {
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(tree, tree.root_path(), &WalkOptions::default(), |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

fn nothing_above(_: &Path, _: &str) -> bool {
    false
}

fn query<'a>(caches: &'a Caches, above: &'a dyn Fn(&Path, &str) -> bool) -> CachesQuery<'a> {
    CachesQuery {
        caches,
        above,
        loose: false,
        min_size: 0,
        filters: Filters::default(),
        sort: SortKey::Size,
        reverse: false,
        limit: None,
        size: SizeKind::Apparent,
        after: None,
    }
}

/// Each row's path, rule, project and whether it is confirmed.
fn rows(tree: &MemProvider, q: &CachesQuery<'_>) -> Vec<(String, String, Option<String>, bool)> {
    let (arena, rollup) = scan(tree);
    let view = ArenaView::new(&arena, &rollup, tree.root_path().to_owned());
    caches(&view, q)
        .entries
        .into_iter()
        .map(|e| (e.path, e.rule, e.project_root, e.confirmed))
        .collect()
}

fn row(
    path: &str,
    rule: &str,
    project: Option<&str>,
    confirmed: bool,
) -> (String, String, Option<String>, bool) {
    (
        path.to_owned(),
        rule.to_owned(),
        project.map(str::to_owned),
        confirmed,
    )
}

#[test]
fn p2_qry_05_a_name_needs_its_marker_unless_loose() {
    let mut tree = MemProvider::new("/p");
    tree.file("app/package.json", 700)
        .file("app/node_modules/x/index.js", 3 * MIB)
        .file("app/node_modules/y/node_modules/z/index.js", MIB)
        .file("rust/Cargo.toml", 400)
        .file("rust/target/debug/bin", 2 * MIB)
        .file("stray/target/debug/leftover", 5 * MIB);
    let vendored = Caches::vendored();
    let q = query(&vendored, &nothing_above);
    // The nested node_modules is part of the outer one; stray/target has
    // no Cargo.toml above it.
    assert_eq!(
        rows(&tree, &q),
        [
            row("/p/app/node_modules", "node_modules", Some("/p/app"), true),
            row("/p/rust/target", "target", Some("/p/rust"), true),
        ]
    );
    let loose = CachesQuery { loose: true, ..q };
    assert_eq!(
        rows(&tree, &loose),
        [
            row("/p/stray/target", "target", None, false),
            row("/p/app/node_modules", "node_modules", Some("/p/app"), true),
            row("/p/rust/target", "target", Some("/p/rust"), true),
        ]
    );
}

#[test]
fn p2_qry_05_the_nearest_marker_names_the_project() {
    let mut tree = MemProvider::new("/p");
    tree.file("mono/package.json", 400)
        .file("mono/packages/web/package.json", 300)
        .file("mono/packages/web/node_modules/react/index.js", 80 << 10)
        .file("mono/tools/scratch/node_modules/helper/index.js", 8 << 10)
        .file("py/requirements.txt", 200)
        .file("py/sub/pyproject.toml", 200)
        .file("py/sub/pkg/__pycache__/m.pyc", 4 << 10);
    let vendored = Caches::vendored();
    let q = query(&vendored, &nothing_above);
    assert_eq!(
        rows(&tree, &q),
        [
            row(
                "/p/mono/packages/web/node_modules",
                "node_modules",
                Some("/p/mono/packages/web"),
                true
            ),
            row(
                "/p/mono/tools/scratch/node_modules",
                "node_modules",
                Some("/p/mono"),
                true
            ),
            // Any of the rule's markers: the nearer pyproject.toml, not the
            // farther requirements.txt.
            row(
                "/p/py/sub/pkg/__pycache__",
                "__pycache__",
                Some("/p/py/sub"),
                true
            ),
        ]
    );
}

#[test]
fn p2_qry_05_markers_above_the_root_and_a_cache_at_the_root() {
    let mut tree = MemProvider::new("/w/crate/target");
    tree.file("debug/bin", MIB);
    let above = |dir: &Path, marker: &str| dir == Path::new("/w/crate") && marker == "Cargo.toml";
    let vendored = Caches::vendored();
    let q = query(&vendored, &above);
    assert_eq!(
        rows(&tree, &q),
        [row("/w/crate/target", "target", Some("/w/crate"), true)]
    );
    // Under the project, from a subdirectory of it: a name only a tool
    // gives is found through the marker above the path; a target there is
    // the crate's own folder (P5-CORE-22: cargo's is beside its marker).
    let mut tree = MemProvider::new("/w/crate/src");
    tree.file("target/debug/bin", MIB)
        .file("web/node_modules/x/index.js", MIB);
    let above = |dir: &Path, marker: &str| {
        dir == Path::new("/w/crate") && matches!(marker, "Cargo.toml" | "package.json")
    };
    assert_eq!(
        rows(&tree, &query(&vendored, &above)),
        [row(
            "/w/crate/src/web/node_modules",
            "node_modules",
            Some("/w/crate"),
            true
        )]
    );
}

#[test]
fn p2_qry_05_a_marker_beyond_a_directory_of_the_rules_name_confirms_that_one() {
    // A tree inside a cargo project's target (as the reference fixture is,
    // under the checkout's): the checkout's Cargo.toml confirms its
    // target, not a target inside it.
    let mut tree = MemProvider::new("/w/target/fixtures/tree");
    tree.file("cases/no-marker/target/debug/leftover", 32 << 10)
        .file("cases/no-marker/node_modules/pkg/index.js", 2 << 10);
    let above = |dir: &Path, marker: &str| {
        dir == Path::new("/w") && matches!(marker, "Cargo.toml" | "package.json")
    };
    let vendored = Caches::vendored();
    let q = query(&vendored, &above);
    // node_modules has no ancestor of its own name: /w's package.json
    // confirms it.
    assert_eq!(
        rows(&tree, &q),
        [row(
            "/w/target/fixtures/tree/cases/no-marker/node_modules",
            "node_modules",
            Some("/w"),
            true
        )]
    );
}

#[test]
fn p2_qry_05_derived_data_under_xcode_only() {
    let mut tree = MemProvider::new("/Users/a");
    tree.file(
        "Library/Developer/Xcode/DerivedData/App-x/Build/app",
        2 * MIB,
    )
    .file("elsewhere/DerivedData/stray.o", MIB);
    let vendored = Caches::vendored();
    let q = query(&vendored, &nothing_above);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/Users/a"));
    let page = caches(&view, &q);
    assert_eq!(page.entries.len(), 1);
    let row = &page.entries[0];
    assert_eq!(row.path, "/Users/a/Library/Developer/Xcode/DerivedData");
    assert_eq!(row.regenerable_by, "xcodebuild");
    assert!(row.project_root.is_none());
    assert!(!row.cachedir_tag);
}

#[test]
fn p2_qry_05_min_size_limit_and_sort() {
    let mut tree = MemProvider::new("/p");
    tree.file("a/package.json", 1)
        .file("a/node_modules/big", 30 * MIB)
        .file("a/.next/cache", 12 * MIB)
        .file("b/package.json", 1)
        .file("b/node_modules/small", 2 * MIB);
    let vendored = Caches::vendored();
    let mut q = query(&vendored, &nothing_above);
    q.min_size = 10 * MIB;
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/p"));
    let page = caches(&view, &q);
    let paths: Vec<&str> = page.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["/p/a/node_modules", "/p/a/.next"]);
    assert_eq!(page.total_count, 2);
    q.limit = Some(1);
    q.sort = SortKey::Path;
    let page = caches(&view, &q);
    let paths: Vec<&str> = page.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["/p/a/.next"]);
    assert_eq!(page.total_count, 2);
}

#[test]
fn p2_qry_05_by_project_sums_each_projects_caches() {
    let mut tree = MemProvider::new("/p");
    tree.file("a/package.json", 1)
        .file("a/node_modules/big", 30 * MIB)
        .file("a/.next/cache", 12 * MIB)
        .file("b/package.json", 1)
        .file("b/node_modules/small", 2 * MIB)
        .file("c/Cargo.toml", 1)
        .file("c/target/debug/bin", 20 * MIB);
    let vendored = Caches::vendored();
    let mut q = query(&vendored, &nothing_above);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/p"));
    let page = projects(&view, &q);
    let got: Vec<(Option<&str>, u64, u64, Vec<&str>)> = page
        .entries
        .iter()
        .map(|p| {
            (
                p.project_root.as_deref(),
                p.apparent_bytes,
                p.cache_count,
                p.caches.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (
                Some("/p/a"),
                42 * MIB,
                2,
                vec!["/p/a/node_modules", "/p/a/.next"]
            ),
            (Some("/p/c"), 20 * MIB, 1, vec!["/p/c/target"]),
            (Some("/p/b"), 2 * MIB, 1, vec!["/p/b/node_modules"]),
        ]
    );
    // --min-size is a project's total.
    q.min_size = 15 * MIB;
    let page = projects(&view, &q);
    let kept: Vec<Option<&str>> = page
        .entries
        .iter()
        .map(|p| p.project_root.as_deref())
        .collect();
    assert_eq!(kept, [Some("/p/a"), Some("/p/c")]);
    assert_eq!(page.total_count, 2);
}

#[test]
fn p2_qry_05_loose_gives_way_to_a_confirmed_cache_inside() {
    // build/ has no gradle or cmake marker above it: under --loose it is a
    // row until a confirmed cache turns up inside it, and then it gives way
    // to what is inside.
    let mut tree = MemProvider::new("/r");
    tree.file("build/tools/web/package.json", 300)
        .file("build/tools/web/node_modules/x/index.js", 2 * MIB)
        .file("build/other/target/debug/bin", MIB)
        .file("stray/target/x/node_modules/y/index.js", MIB);
    let vendored = Caches::vendored();
    let q = CachesQuery {
        loose: true,
        ..query(&vendored, &nothing_above)
    };
    assert_eq!(
        rows(&tree, &q),
        [
            row(
                "/r/build/tools/web/node_modules",
                "node_modules",
                Some("/r/build/tools/web"),
                true
            ),
            // Inside the row that gave way: a row of its own.
            row("/r/build/other/target", "target", None, false),
            // Inside a row that stands: part of it.
            row("/r/stray/target", "target", None, false),
        ]
    );
    // Without --loose, only the confirmed one.
    assert_eq!(
        rows(&tree, &query(&vendored, &nothing_above)),
        [row(
            "/r/build/tools/web/node_modules",
            "node_modules",
            Some("/r/build/tools/web"),
            true
        )]
    );
}

#[test]
fn p2_qry_05_the_nearest_marker_chooses_the_rule() {
    let mut tree = MemProvider::new("/r");
    tree.file("build.gradle", 100)
        .file("native/CMakeLists.txt", 100)
        .file("native/build/app.o", MIB)
        .file("build/libs/app.jar", MIB);
    let vendored = Caches::vendored();
    let q = query(&vendored, &nothing_above);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
    let page = caches(&view, &q);
    let got: Vec<(&str, &str, Option<&str>)> = page
        .entries
        .iter()
        .map(|e| (e.path.as_str(), e.regenerable_by, e.project_root.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("/r/build", "gradle build", Some("/r")),
            ("/r/native/build", "cmake --build", Some("/r/native")),
        ]
    );
}

#[test]
fn p2_qry_05_a_project_row_names_its_ten_largest_caches() {
    let mut tree = MemProvider::new("/r");
    tree.file("pyproject.toml", 100);
    for i in 0..12u64 {
        tree.file(format!("pkg{i:02}/__pycache__/m.pyc"), (i + 1) << 10);
    }
    let vendored = Caches::vendored();
    let q = query(&vendored, &nothing_above);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
    let page = projects(&view, &q);
    assert_eq!(page.entries.len(), 1);
    let row = &page.entries[0];
    assert_eq!(row.cache_count, 12);
    assert_eq!(row.caches.len(), super::PROJECT_CACHES);
    assert_eq!(row.caches[0], "/r/pkg11/__pycache__");
    assert_eq!(row.apparent_bytes, (1..=12).sum::<u64>() << 10);
}

// P2-QRY-11: the sparse read of a saved scan.

/// What a test says the directories above the root hold.
type Above<'a> = &'a dyn Fn(&Path, &str) -> bool;

fn meta(root: &Path) -> ScanMeta {
    ScanMeta {
        scan_id: ScanId::new(b"caches", 1, [0; 8]),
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

/// The scan of `root` in `arena`, saved under `dir` and opened.
fn saved(arena: &Arena, rollup: &RollUp, root: &Path, dir: &Path) -> Index {
    let meta = meta(root);
    IndexWriter::write(arena, rollup, &meta, dir).unwrap();
    Index::open(&index_path(dir, &meta.scan_id)).unwrap()
}

/// Whether `view` would be read sparsely under `table`: its directories and
/// its files of the names looked for, from the saved scan's two tables.
fn sparse(view: &(impl TreeView + ?Sized), table: &Caches) -> bool {
    let markers = rule_markers(table);
    let wanted = looked_for(&markers);
    matches!(
        Entries::new(view, view.node(0).last_id, &wanted),
        Entries::Saved { .. }
    )
}

/// Asserts that `caches` and `caches --by-project`, with and without
/// `--loose`, answer on `index` as on `arena` for the subtree at `dir`: how
/// many rows they hold, for a check that the comparison compared something.
fn same_answers(
    arena: &ArenaView<'_>,
    index: &Index,
    dir: u32,
    table: &Caches,
    above: Above<'_>,
) -> usize {
    let (want, got) = (Subtree::new(arena, dir), Subtree::new(index, dir));
    let mut rows = 0;
    for loose in [false, true] {
        let q = CachesQuery {
            loose,
            ..query(table, above)
        };
        let page = caches(&want, &q);
        assert_eq!(caches(&got, &q), page, "{dir}, loose {loose}");
        assert_eq!(
            projects(&got, &q),
            projects(&want, &q),
            "{dir}, loose {loose}, by project"
        );
        rows += page.entries.len();
    }
    rows
}

#[test]
fn p2_qry_11_the_index_answers_as_the_arena_on_the_fixture_tree() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().root()).unwrap();
    let mut arena = Arena::new(Attrs::Basic);
    walk(&root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let index = saved(&arena, &rollup, &root, &env.tmp_dir());
    let view = ArenaView::new(&arena, &rollup, root.clone());
    let vendored = Caches::vendored();
    assert!(sparse(&index, &vendored));
    // Markers above: none, or every one in the directory above the root
    // (the fixture is inside a cargo checkout, whose Cargo.toml confirms
    // what no marker inside the tree does).
    let parent = root.parent().unwrap().to_owned();
    let all_above = move |dir: &Path, _: &str| dir == parent;
    let aboves: [Above<'_>; 2] = [&nothing_above, &all_above];
    // The root, the cases, the home and its projects: every directory down
    // to depth 3.
    let mut rows = 0;
    for dir in (0..view.len()).filter(|&id| {
        let node = view.node(id);
        node.is_dir() && node.depth <= 3
    }) {
        for above in aboves {
            rows += same_answers(&view, &index, dir, &vendored, above);
        }
    }
    assert!(index.failure().is_none(), "{:?}", index.failure());
    assert!(rows > 100, "{rows} rows");
    // Each kind of row is among them: a tag's, a marker's, and a name
    // without its marker.
    let q = CachesQuery {
        loose: true,
        ..query(&vendored, &nothing_above)
    };
    let page = caches(&index, &q);
    let path = |p: &str| format!("{}/{p}", root.display());
    let row = |p: &str| page.entries.iter().find(|e| e.path == path(p)).unwrap();
    let valid = row("cases/cachedir/valid");
    assert_eq!(
        (valid.rule.as_str(), valid.cachedir_tag),
        ("CACHEDIR.TAG", true)
    );
    let target = row("home/Projects/rust-cli/target");
    assert!(target.confirmed && target.cachedir_tag);
    assert!(!row("cases/no-marker/target").confirmed);
    assert!(
        page.entries
            .iter()
            .all(|e| !e.path.starts_with(&path("cases/cachedir/wrong-signature")))
    );
}

#[test]
fn p2_qry_11_every_marker_of_the_rules_is_read() {
    // The vendored rules and a user's, whose markers no other rule has: one
    // spelled outside ASCII, with a quote.
    let user = Caches::parse(
        r#"
[[rule]]
name = "cmake-build-*"
markers = ["CMakePresets.json", "it's ünïcode.txt"]
regenerable_by = "cmake --build"
"#,
        "caches.toml",
    )
    .unwrap();
    let table = Caches::vendored().merged(user);
    // A project for each marker of each rule, holding that marker alone and
    // a directory of the rule's name: confirmed by that marker only.
    let mut tree = MemProvider::new("/m");
    let mut projects_made = Vec::new();
    for (r, rule) in table.rules().iter().enumerate() {
        let (Confirm::Markers(markers), Some(name)) = (&rule.confirm, &rule.name) else {
            continue;
        };
        for (k, marker) in markers.iter().enumerate() {
            let project = format!("p{r:02}-{k}");
            tree.file(format!("{project}/{marker}"), 100)
                .file(format!("{project}/{}/f", name.replace('*', "debug")), MIB);
            projects_made.push(format!("/m/{project}"));
        }
    }
    assert!(projects_made.len() >= 20, "{}", projects_made.len());
    let env = TestEnv::new();
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/m"));
    let index = saved(&arena, &rollup, Path::new("/m"), &env.tmp_dir());
    assert!(sparse(&index, &table));
    for loose in [false, true] {
        let q = CachesQuery {
            loose,
            ..query(&table, &nothing_above)
        };
        let page = caches(&index, &q);
        assert_eq!(page, caches(&view, &q), "loose {loose}");
        // Every project's cache, each confirmed by its marker.
        let mut found: Vec<String> = page
            .entries
            .iter()
            .filter(|e| e.confirmed)
            .filter_map(|e| e.project_root.clone())
            .collect();
        found.sort();
        assert_eq!(found, projects_made, "loose {loose}");
    }
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

#[test]
fn p2_qry_11_more_markers_than_a_statement_takes_read_every_entry() {
    let markers: Vec<String> = (0..300).map(|i| format!("\"m{i:03}\"")).collect();
    let user = Caches::parse(
        &format!(
            "[[rule]]\nname = \"out\"\nmarkers = [{}]\nregenerable_by = \"unknown\"\n",
            markers.join(", ")
        ),
        "caches.toml",
    )
    .unwrap();
    let table = Caches::vendored().merged(user);
    let mut tree = MemProvider::new("/r");
    tree.file("a/m299", 10)
        .file("a/out/x", MIB)
        .file("b/package.json", 10)
        .file("b/node_modules/y", MIB);
    let env = TestEnv::new();
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
    let index = saved(&arena, &rollup, Path::new("/r"), &env.tmp_dir());
    // The names do not fit one statement: the pass reads every entry, and
    // answers as the arena.
    assert!(!sparse(&index, &table));
    let q = query(&table, &nothing_above);
    let page = caches(&index, &q);
    assert_eq!(page, caches(&view, &q));
    let paths: Vec<&str> = page.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["/r/a/out", "/r/b/node_modules"]);
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

/// More directories and marker files than a page holds, in projects whose
/// caches hold directories and markers of their own, which the pass passes
/// over; every third project has no marker, so that under `--loose` its
/// name is a row and the pass reads on inside it, and every seventh has a
/// cargo project inside.
fn many_projects() -> MemProvider {
    let mut tree = MemProvider::new("/w");
    for i in 0..1500 {
        let p = format!("proj{i:04}");
        if i % 3 != 0 {
            tree.file(format!("{p}/package.json"), 10);
        }
        tree.file(format!("{p}/node_modules/a/b/index.js"), 4096)
            .file(format!("{p}/node_modules/a/package.json"), 10)
            .file(format!("{p}/node_modules/c/node_modules/d/x.js"), 4096)
            .file(format!("{p}/src/lib/m.js"), 100);
        if i % 7 == 0 {
            tree.file(format!("{p}/sub/Cargo.toml"), 10)
                .file(format!("{p}/sub/target/debug/bin"), 8192);
        }
    }
    tree
}

#[test]
fn p2_qry_11_pages_and_the_caches_passed_over_answer_as_the_arena() {
    let tree = many_projects();
    let env = TestEnv::new();
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/w"));
    let index = saved(&arena, &rollup, Path::new("/w"), &env.tmp_dir());
    let vendored = Caches::vendored();
    assert!(sparse(&index, &vendored));
    assert!(index.node(0).dir_count > 10 * 1024);
    // Without --loose, the 1,000 node_modules a package.json confirms and
    // the 215 targets; with it, also the 500 node_modules none confirms,
    // each holding its inner one, which the outer's name keeps from its
    // marker.
    let rows = same_answers(&view, &index, 0, &vendored, &nothing_above);
    assert_eq!(rows, 1215 + 1715);
    // A subtree that starts and ends inside a page: proj0700, its
    // node_modules and its target, with and without --loose.
    let (some, _) = view.child_dirs(0)[700];
    assert_eq!(view.path(some), b"proj0700");
    assert_eq!(
        same_answers(&view, &index, some, &vendored, &nothing_above),
        4
    );
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

#[test]
fn p2_qry_11_the_readers_give_each_row_once_in_id_order() {
    let tree = many_projects();
    let env = TestEnv::new();
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/w"));
    let index = saved(&arena, &rollup, Path::new("/w"), &env.tmp_dir());
    let names: [&[u8]; 2] = [b"package.json", b"Cargo.toml"];
    let last = view.node(0).last_id;
    let dirs: Vec<u32> = (0..=last).filter(|&id| view.node(id).is_dir()).collect();
    let files: Vec<u32> = (0..=last)
        .filter(|&id| !view.node(id).is_dir() && names.contains(&&*view.name(id)))
        .collect();
    assert!(dirs.len() > 10 * 1024 && files.len() > 2 * 1024);
    let read_dirs: Vec<u32> = index.dirs_in(0, last).map(|r| r.id).collect();
    assert_eq!(read_dirs, dirs);
    let read_files: Vec<u32> = index
        .files_named(0, last, &names)
        .unwrap()
        .map(|r| r.id)
        .collect();
    assert_eq!(read_files, files);
    // Read up to a bound at a time: each row once, none past its bound.
    for stride in [1, 300, 5000] {
        let mut bounded = index.files_named(0, last, &names).unwrap();
        let (mut got, mut upto) = (Vec::new(), 0);
        while upto <= last {
            while let Some(row) = bounded.next_upto(upto) {
                assert!(row.id <= upto, "{} past {upto}", row.id);
                got.push(row.id);
            }
            // Nothing past the bound was read.
            assert_eq!(bounded.reach(), None, "upto {upto}");
            upto += stride;
        }
        got.extend(bounded.map(|r| r.id));
        assert_eq!(got, files, "stride {stride}");
    }
    // Each row's name and ids, as the arena has them (but the root's,
    // whose row holds its whole path).
    for row in index.dirs_in(0, last).skip(1).step_by(97) {
        let node = view.node(row.id);
        assert_eq!(
            (row.files_end, row.last_id, &*row.name),
            (node.files_end, node.last_id, &*view.name(row.id))
        );
    }
    // Passing over stretches of ids, within a page and across pages, then
    // taking a row: each the first not passed over, as a cursor over the
    // ids read whole takes it.
    let model = |ids: &[u32], stride: u32| -> Vec<u32> {
        let (mut out, mut at, mut to) = (Vec::new(), 0, 0);
        while to <= last {
            while ids.get(at).is_some_and(|&id| id < to) {
                at += 1;
            }
            out.extend(ids.get(at).copied());
            at += 1;
            to += stride;
        }
        out
    };
    for stride in [3, 700, 2500] {
        let mut skipping_dirs = index.dirs_in(0, last);
        let mut skipping_files = index.files_named(0, last, &names).unwrap();
        let (mut got_dirs, mut got_files) = (Vec::new(), Vec::new());
        let mut to = 0;
        while to <= last {
            skipping_dirs.skip_to(to);
            skipping_files.skip_to(to);
            got_dirs.extend(skipping_dirs.next().map(|r| r.id));
            got_files.extend(skipping_files.next().map(|r| r.id));
            to += stride;
        }
        assert_eq!(got_dirs, model(&dirs, stride), "stride {stride}");
        assert_eq!(got_files, model(&files, stride), "stride {stride}");
    }
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

#[test]
fn p2_qry_11_a_cache_passed_over_is_not_read() {
    // A confirmed node_modules of more directories than a page holds, and
    // in its last one a marker whose row is damaged. The walk passed over
    // the cache once it was confirmed, and never read that row; nor does
    // the sparse read, whose files are read no further than its
    // directories, and which passes over the cache in both.
    let mut tree = MemProvider::new("/r");
    tree.file("app/package.json", 10);
    for i in 0..1500 {
        tree.file(format!("app/node_modules/m{i:04}/index.js"), 4096);
    }
    tree.file("app/node_modules/m1499/package.json", 10);
    tree.file("z/package.json", 10)
        .file("z/node_modules/x", 4096);
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let (arena, rollup) = scan(&tree);
    let index = saved(&arena, &rollup, Path::new("/r"), &dir);
    let damaged = (0..index.len())
        .find(|&id| index.path(id) == b"app/node_modules/m1499/package.json")
        .unwrap();
    drop(index);
    let file = index_path(&dir, &meta(Path::new("/r")).scan_id);
    let db = Connection::open(&file).unwrap();
    db.execute("UPDATE files SET parent_id = id WHERE id = ?1", [damaged])
        .unwrap();
    drop(db);
    let index = Index::open(&file).unwrap();
    let vendored = Caches::vendored();
    assert!(sparse(&index, &vendored));
    let rows: Vec<String> = caches(&index, &query(&vendored, &nothing_above))
        .entries
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert_eq!(rows, ["/r/app/node_modules", "/r/z/node_modules"]);
    assert!(index.failure().is_none(), "{:?}", index.failure());
    // A read that reaches the row fails.
    let last = index.node(0).last_id;
    let wanted: [&[u8]; 1] = [b"package.json"];
    let _ = index.files_named(0, last, &wanted).unwrap().count();
    assert!(
        index
            .failure()
            .is_some_and(|f| f.starts_with(&format!("files row {damaged}: its parent_id"))),
        "{:?}",
        index.failure()
    );
}

/// Random trees of cache names, markers, tags and other files.
fn random_tree(picks: &[(Vec<u8>, u8, bool)]) -> MemProvider {
    const DIRS: [&str; 8] = [
        "node_modules",
        "target",
        "build",
        "src",
        "a",
        "__pycache__",
        "CACHEDIR.TAG",
        "Pods",
    ];
    const FILES: [&str; 8] = [
        "package.json",
        "Cargo.toml",
        "CMakeLists.txt",
        "CACHEDIR.TAG",
        "x.js",
        "setup.py",
        "Podfile",
        "README",
    ];
    let mut tree = MemProvider::new("/r");
    for (i, (dirs, file, as_dir)) in picks.iter().enumerate() {
        let mut path: Vec<String> = dirs
            .iter()
            .map(|&d| DIRS[usize::from(d) % DIRS.len()].to_owned())
            .collect();
        // Files of the same name in the same directory are one file.
        let name = FILES[usize::from(*file) % FILES.len()];
        if *as_dir {
            path.push(format!("{name}{i}"));
            tree.dir(path.join("/"));
        } else {
            path.push(name.to_owned());
            tree.file(path.join("/"), 4096 * (i as u64 + 1));
        }
    }
    tree
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn p2_qry_11_random_trees_answer_as_the_arena(
        picks in prop::collection::vec(
            (prop::collection::vec(any::<u8>(), 0..5), any::<u8>(), any::<bool>()),
            1..40,
        ),
    ) {
        let tree = random_tree(&picks);
        let env = TestEnv::new();
        let (arena, rollup) = scan(&tree);
        let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
        let index = saved(&arena, &rollup, Path::new("/r"), &env.tmp_dir());
        let vendored = Caches::vendored();
        let above = |dir: &Path, marker: &str| dir == Path::new("/") && marker == "Cargo.toml";
        for dir in (0..view.len()).filter(|&id| view.node(id).is_dir()) {
            same_answers(&view, &index, dir, &vendored, &above);
        }
        prop_assert!(index.failure().is_none(), "{:?}", index.failure());
    }
}

/// A small index whose ids are known, under `dir`, changed by `sql`:
/// `/t` holding `p` (1) holding `package.json` (2) and `node_modules` (3)
/// holding `x` (4), and `q` (5) holding `target` (6) holding `y` (7).
fn layout(dir: &Path, sql: &str) -> Index {
    let mut tree = MemProvider::new("/t");
    tree.file("p/package.json", 10)
        .file("p/node_modules/x", MIB)
        .file("q/target/y", MIB);
    let (arena, rollup) = scan(&tree);
    let meta = meta(Path::new("/t"));
    IndexWriter::write(&arena, &rollup, &meta, dir).unwrap();
    let file = index_path(dir, &meta.scan_id);
    let db = Connection::open(&file).unwrap();
    db.execute_batch(sql).unwrap();
    drop(db);
    Index::open(&file).unwrap()
}

#[test]
fn p2_qry_11_rows_out_of_layout_fail_the_read_and_the_pass_ends() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let sound = layout(&dir.join("sound"), "");
    let paths: Vec<Vec<u8>> = (0..sound.len()).map(|id| sound.path(id)).collect();
    assert_eq!(
        paths,
        [
            &b""[..],
            b"p",
            b"p/package.json",
            b"p/node_modules",
            b"p/node_modules/x",
            b"q",
            b"q/target",
            b"q/target/y"
        ],
        "the ids the cases name"
    );
    let vendored = Caches::vendored();
    let q = query(&vendored, &nothing_above);
    let rows: Vec<String> = caches(&sound, &q)
        .entries
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert_eq!(rows, ["/t/p/node_modules"]);
    assert!(sound.failure().is_none());
    // Each case: the rows it changes, the subtree read (its first id), and
    // the start of what the read reports.
    let cases = [
        (
            "UPDATE dirs SET parent_id = 3 WHERE id = 1",
            0,
            "dirs row 1: its parent_id 3 is not below its id",
        ),
        (
            "UPDATE dirs SET last_id = 8 WHERE id = 3",
            0,
            "dirs row 3: id <= files_end <= last_id < n_entries fails",
        ),
        (
            "UPDATE files SET parent_id = 2 WHERE id = 2",
            0,
            "files row 2: its parent_id 2 is not below its id",
        ),
        (
            "UPDATE files SET parent_id = 0 WHERE id = 2",
            1,
            "files row 2: its parent_id 0 and last_id 2 put it outside the subtree of the entry \
             1, which ends at 4",
        ),
        (
            "UPDATE dirs SET last_id = 5 WHERE id = 3",
            1,
            "dirs row 3: its parent_id 1 and last_id 5 put it outside the subtree of the entry \
             1, which ends at 4",
        ),
    ];
    for (n, (sql, first, reported)) in cases.into_iter().enumerate() {
        // The two readers, alone.
        let index = layout(&dir.join(format!("{n}-readers")), sql);
        let last = if first == 0 { 7 } else { 4 };
        let wanted: [&[u8]; 1] = [b"package.json"];
        let dirs = index.dirs_in(first, last).count();
        let files = index.files_named(first, last, &wanted).unwrap().count();
        let failure = index.failure();
        assert!(
            failure.as_deref().is_some_and(|f| f.starts_with(reported)),
            "{sql}: {failure:?} ({dirs} dirs, {files} files)"
        );
        // The verb: it ends, and the read has failed.
        let index = layout(&dir.join(format!("{n}-caches")), sql);
        if first == 0 {
            caches(&index, &q);
        } else {
            caches(&Subtree::new(&index, first), &q);
        }
        assert!(index.failure().is_some(), "{sql}");
    }
}

#[test]
fn p5_cli_01_a_cache_under_a_non_utf8_directory_carries_path_raw() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    use crate::envelope::base64;
    let mut tree = MemProvider::new("/p");
    tree.file(Path::new(OsStr::from_bytes(b"caf\xe9/package.json")), 1)
        .file(
            Path::new(OsStr::from_bytes(b"caf\xe9/node_modules/big")),
            30 * MIB,
        )
        .file("ok/package.json", 1)
        .file("ok/node_modules/small", 2 * MIB);
    let vendored = Caches::vendored();
    let q = query(&vendored, &nothing_above);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/p"));
    let got: Vec<_> = caches(&view, &q)
        .entries
        .into_iter()
        .map(|e| (e.path, e.path_raw, e.project_root, e.project_root_raw))
        .collect();
    assert_eq!(
        got,
        [
            (
                "/p/caf\u{fffd}/node_modules".to_owned(),
                Some(base64(b"/p/caf\xe9/node_modules")),
                Some("/p/caf\u{fffd}".to_owned()),
                Some(base64(b"/p/caf\xe9")),
            ),
            (
                "/p/ok/node_modules".to_owned(),
                None,
                Some("/p/ok".to_owned()),
                None
            ),
        ]
    );
    let got: Vec<_> = projects(&view, &q)
        .entries
        .into_iter()
        .map(|p| (p.project_root, p.project_root_raw))
        .collect();
    assert_eq!(
        got,
        [
            (
                Some("/p/caf\u{fffd}".to_owned()),
                Some(base64(b"/p/caf\xe9"))
            ),
            (Some("/p/ok".to_owned()), None),
        ]
    );
}

/// P5-SEC-19: `caches` and `caches --by-project`, `--limit 5`, of a
/// chain of 800 directories of 200-byte names, each the project of a
/// `node_modules` of one byte beside a `package.json`, hold the paths of
/// the rows they list, not two for each of the 801 caches they find:
/// measured from outside, in a child process.
#[test]
fn p5_sec_19_caches_hold_the_paths_of_the_rows_they_list() {
    if !measurable() {
        return;
    }
    let env = TestEnv::new();
    let scans = env.tmp_dir().join("scans");
    chains(&scans, Beside::Cache);
    in_a_child(
        &env,
        "query::caches::tests::p5_sec_19_caches_in_a_child_process",
        &scans,
    );
}

#[test]
#[ignore = "run in a child process by p5_sec_19_caches_hold_the_paths_of_the_rows_they_list"]
fn p5_sec_19_caches_in_a_child_process() {
    let Some(scans) = measuring("query::caches::tests::p5_sec_19_caches_in_a_child_process") else {
        return;
    };
    let vendored = Caches::vendored();
    let q = CachesQuery {
        limit: Some(5),
        ..query(&vendored, &nothing_above)
    };
    let by_path = CachesQuery {
        sort: SortKey::Path,
        ..query(&vendored, &nothing_above)
    };
    let by_path = CachesQuery {
        limit: Some(5),
        ..by_path
    };
    let run = |index: &Index| {
        (
            caches(index, &q),
            caches(index, &by_path),
            projects(index, &q),
        )
    };
    run(&opened(&scans, "warm"));
    let deep = opened(&scans, "deep");
    let ((each, by_path, grouped), grew) = grown(|| run(&deep));
    let levels = u64::from(DEEP.0) + 1;
    let deep = CHAIN_ROOT.len() + usize::try_from(DEEP.0).unwrap() * (DEEP.1 + 1);
    // Equal sizes by path: the deepest first.
    for page in [&each, &by_path] {
        assert_eq!(page.total_count, levels);
        assert_eq!(page.entries.len(), 5);
        assert_eq!(page.entries[0].path.len(), deep + "/node_modules".len());
        assert_eq!(
            page.entries[0].project_root.as_ref().map(String::len),
            Some(deep)
        );
    }
    // Equal projects by path: the root first, a prefix of every other.
    assert_eq!(grouped.total_count, levels);
    assert_eq!(grouped.entries.len(), 5);
    assert_eq!(grouped.entries[0].project_root.as_deref(), Some(CHAIN_ROOT));
    assert_eq!(
        grouped.entries[1].caches,
        [format!("{CHAIN_ROOT}/{}/node_modules", "d".repeat(DEEP.1))]
    );
    eprintln!("caches raised the peak by {grew} bytes");
    assert!(grew < DEEP_GROWTH, "caches raised the peak by {grew} bytes");
}

/// A tree of the projects and caches `picks` name: each under up to three
/// directories whose names sort apart once a `/` follows them, a cache of
/// a size from a few, with its marker or without, so that projects and
/// caches of equal sizes, which paths order, are many.
fn projects_tree(picks: &[(Vec<u8>, u8, u8)]) -> MemProvider {
    const DIRS: [&str; 4] = ["a", "a.b", "a-b", "a b"];
    // A cache and the marker that confirms it, if any.
    const CACHES: [(&str, Option<&str>); 4] = [
        ("node_modules", Some("package.json")),
        ("target", Some("Cargo.toml")),
        ("__pycache__", Some("pyproject.toml")),
        ("node_modules", None),
    ];
    let mut tree = MemProvider::new("/r");
    for (i, (dirs, cache, size)) in picks.iter().enumerate() {
        let project: Vec<&str> = dirs
            .iter()
            .map(|&d| DIRS[usize::from(d) % DIRS.len()])
            .collect();
        let project = project.join("/");
        let (name, marker) = CACHES[usize::from(*cache) % CACHES.len()];
        let at = |rest: &str| {
            if project.is_empty() {
                rest.to_owned()
            } else {
                format!("{project}/{rest}")
            }
        };
        if let Some(marker) = marker {
            tree.file(at(marker), 0);
        }
        tree.file(at(&format!("{name}/f{i}")), MIB * u64::from(size % 3));
    }
    tree
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// P5-SEC-19: under a limit, `caches` and `caches --by-project`,
    /// which hold a path for at most as many rows as the limit, list the
    /// rows the whole list gives first, in its order; the whole list of
    /// projects is ranked by its key, path among equals, and each project
    /// names its largest caches, path among equals, for random trees with
    /// many equal sizes, under each sort, reversed or not.
    #[test]
    fn p5_sec_19_a_limits_caches_list_what_the_whole_list_lists_first(
        picks in prop::collection::vec(
            (prop::collection::vec(any::<u8>(), 0..3), any::<u8>(), any::<u8>()),
            1..30,
        ),
    ) {
        let tree = projects_tree(&picks);
        let (arena, rollup) = scan(&tree);
        let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
        let vendored = Caches::vendored();
        for sort in [SortKey::Size, SortKey::Count, SortKey::Mtime, SortKey::Path] {
            for reverse in [false, true] {
                let q = CachesQuery { sort, reverse, ..query(&vendored, &nothing_above) };
                let each = caches(&view, &q);
                let grouped = projects(&view, &q);
                // The order a full sort gives the projects.
                let key = |p: &crate::envelope::ProjectEntry| match sort {
                    SortKey::Size => i128::from(p.apparent_bytes).wrapping_neg(),
                    SortKey::Count => i128::from(p.cache_count).wrapping_neg(),
                    SortKey::Mtime | SortKey::Path => 0,
                };
                let mut sorted = grouped.entries.clone();
                sorted.sort_by(|a, b| {
                    let (ka, kb) = if reverse { (key(b), key(a)) } else { (key(a), key(b)) };
                    let paths = if reverse && sort == SortKey::Path {
                        b.project_root.cmp(&a.project_root)
                    } else {
                        a.project_root.cmp(&b.project_root)
                    };
                    ka.cmp(&kb).then(paths)
                });
                let order = |e: &[crate::envelope::ProjectEntry]| -> Vec<Option<String>> {
                    e.iter().map(|p| p.project_root.clone()).collect()
                };
                if sort != SortKey::Mtime {
                    prop_assert_eq!(order(&grouped.entries), order(&sorted));
                }
                // Each project's caches: the largest ten, path among equals.
                for project in &grouped.entries {
                    let mut own: Vec<(u64, String)> = each
                        .entries
                        .iter()
                        .filter(|c| c.project_root == project.project_root)
                        .map(|c| (c.apparent_bytes, c.path.clone()))
                        .collect();
                    own.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                    let named: Vec<String> = own.into_iter().take(super::PROJECT_CACHES).map(|c| c.1).collect();
                    prop_assert_eq!(&project.caches, &named);
                    prop_assert_eq!(project.cache_count, each.entries.iter().filter(|c| c.project_root == project.project_root).count() as u64);
                }
                for limit in 0..=grouped.entries.len() + 1 {
                    let at_limit = CachesQuery { limit: Some(limit), ..CachesQuery { sort, reverse, ..query(&vendored, &nothing_above) } };
                    let page = projects(&view, &at_limit);
                    prop_assert_eq!(&page.entries[..], &grouped.entries[..limit.min(grouped.entries.len())]);
                    prop_assert_eq!(page.total_count, grouped.total_count);
                }
                for limit in 0..=each.entries.len() + 1 {
                    let at_limit = CachesQuery { limit: Some(limit), ..CachesQuery { sort, reverse, ..query(&vendored, &nothing_above) } };
                    let page = caches(&view, &at_limit);
                    prop_assert_eq!(&page.entries[..], &each.entries[..limit.min(each.entries.len())]);
                    prop_assert_eq!(page.total_count, each.total_count);
                }
            }
        }
    }
}

/// A chain of 100 directories of 20-byte names below [`CHAIN_ROOT`], and
/// at its bottom 1,000 directories, found in their order, each holding a
/// `node_modules` with a file of 1 block, 2 blocks, … when `rising`, else
/// 1,000 blocks, 999, …; each beside a `package.json`, its project, when
/// `confirmed`.
fn projects_broom(rising: bool, confirmed: bool) -> MemProvider {
    let (levels, name, files) = BROOM;
    let mut tree = MemProvider::new(CHAIN_ROOT);
    let chain = vec!["d".repeat(name); levels].join("/");
    for i in 0..files {
        let blocks = if rising { i + 1 } else { files - i };
        if confirmed {
            tree.file(format!("{chain}/p{i:06}/package.json"), 0);
        }
        tree.file(
            format!("{chain}/p{i:06}/node_modules/f"),
            blocks as u64 * 4096,
        );
    }
    tree
}

/// P5-SEC-19: `caches`, `caches --by-project` and a project's ten largest
/// caches, `--limit 5`, over caches each larger than the one the pass
/// found before it, at the bottom of a chain of 100 directories, read no
/// more names than over caches each smaller: they spell the paths of the
/// rows they list, not one for each cache or project that ranks first
/// when it is found (a path of 102 names for each of the 1,000).
#[test]
fn p5_sec_19_caches_spell_no_path_for_each_row_that_ranks_first_when_found() {
    let (levels, _, files) = BROOM;
    let vendored = Caches::vendored();
    let read = |rising| {
        let mut names = Vec::new();
        for confirmed in [true, false] {
            let tree = projects_broom(rising, confirmed);
            let (arena, rollup) = scan(&tree);
            let view = ArenaView::new(&arena, &rollup, PathBuf::from(CHAIN_ROOT));
            let counted = NamesRead::new(&view);
            let q = CachesQuery {
                loose: !confirmed,
                limit: Some(5),
                ..query(&vendored, &nothing_above)
            };
            let largest = if rising { files - 1 } else { 0 };
            let each = caches(&counted, &q);
            names.push(counted.take());
            assert_eq!(each.total_count, files as u64);
            assert!(
                each.entries[0]
                    .path
                    .ends_with(&format!("/p{largest:06}/node_modules")),
                "{}",
                each.entries[0].path
            );
            let grouped = projects(&counted, &q);
            names.push(counted.take());
            let first = &grouped.entries[0];
            if confirmed {
                assert_eq!(grouped.total_count, files as u64);
                assert!(first.caches[0].ends_with(&format!("/p{largest:06}/node_modules")));
            } else {
                // One group, of the caches no marker confirms: its ten
                // largest.
                assert_eq!(grouped.total_count, 1);
                assert_eq!(first.cache_count, files as u64);
                assert_eq!(first.caches.len(), 10);
                assert!(first.caches[0].ends_with(&format!("/p{largest:06}/node_modules")));
            }
        }
        names
    };
    let (rising, falling) = (read(true), read(false));
    eprintln!("names read, sizes rising {rising:?}, falling {falling:?}");
    for (rising, falling) in rising.iter().zip(&falling) {
        assert!(
            *rising <= falling + levels + 3,
            "{rising} names read against {falling}"
        );
    }
    // And at most the names the pass reads, one for each entry of the scan
    // (4,101 with the markers, 3,101 without), and for each of the ten
    // rows listed at most (a project's ten largest caches) two paths of up
    // to 102 names and three names to spare. A path spelled for each cache
    // or project found is 102,000 more.
    let entries = 1 + levels + 4 * files;
    let bound = entries + 10 * 2 * (levels + 5);
    for names in rising.iter().chain(&falling) {
        assert!(*names <= bound, "{names} names read, more than {bound}");
    }
}

/// [`projects_broom`] with every cache of one block: `files` projects,
/// each the project of a `node_modules` of one size, beside a
/// `package.json` when `confirmed`.
fn tied_projects_broom(files: usize, confirmed: bool) -> MemProvider {
    let (levels, name, _) = BROOM;
    let mut tree = MemProvider::new(CHAIN_ROOT);
    let chain = vec!["d".repeat(name); levels].join("/");
    for i in 0..files {
        if confirmed {
            tree.file(format!("{chain}/p{i:06}/package.json"), 0);
        }
        tree.file(format!("{chain}/p{i:06}/node_modules/f"), 4096);
    }
    tree
}

/// P5-SEC-19: `caches` and `caches --by-project`, over 1,000 projects of
/// one size at the bottom of a chain of 100 directories, each with a
/// `node_modules` of one size, with their markers and without (`--loose`),
/// in every sort, reversed or not, order the rows whose keys tie by one
/// name of each, below the directory they share: `--limit 5` reads as
/// many names and entries over the 1,000 as over 10 of them, but for the
/// pass's and a few for each project more; and the whole list spells the
/// chain's names once for the order and once for the rows, not once for
/// each row (102 names for each of the 1,000), twice for a cache and its
/// project.
#[test]
fn p5_sec_19_caches_order_tied_rows_by_a_name_each() {
    let (levels, _, files) = BROOM;
    let vendored = Caches::vendored();
    // The names and entries read over `n` projects, for each query, and
    // the rows listed.
    let read = |n: usize, limit: Option<usize>| {
        let mut reads = Vec::new();
        for confirmed in [true, false] {
            let tree = tied_projects_broom(n, confirmed);
            let (arena, rollup) = scan(&tree);
            let view = ArenaView::new(&arena, &rollup, PathBuf::from(CHAIN_ROOT));
            let counted = NamesRead::new(&view);
            for sort in [SortKey::Size, SortKey::Count, SortKey::Mtime, SortKey::Path] {
                for reverse in [false, true] {
                    let q = CachesQuery {
                        loose: !confirmed,
                        sort,
                        reverse,
                        limit,
                        ..query(&vendored, &nothing_above)
                    };
                    let first = if sort == SortKey::Path && reverse {
                        n - 1
                    } else {
                        0
                    };
                    let each = caches(&counted, &q);
                    let each_reads = (counted.take(), counted.take_nodes());
                    assert_eq!(each.total_count, n as u64);
                    assert_eq!(each.entries.len(), limit.unwrap_or(n).min(n));
                    let cache = format!("/p{first:06}/node_modules");
                    assert!(
                        each.entries[0].path.ends_with(&cache),
                        "{}",
                        each.entries[0].path
                    );
                    let grouped = projects(&counted, &q);
                    let grouped_reads = (counted.take(), counted.take_nodes());
                    if confirmed {
                        assert_eq!(grouped.total_count, n as u64);
                        let project = format!("/p{first:06}");
                        let root = grouped.entries[0].project_root.as_deref().unwrap();
                        assert!(root.ends_with(&project), "{root}");
                    } else {
                        // One group: its ten largest caches, path among equals.
                        assert_eq!(grouped.total_count, 1);
                        assert!(grouped.entries[0].caches[0].ends_with("/p000000/node_modules"));
                    }
                    reads.push((confirmed, sort, reverse, each_reads, grouped_reads));
                }
            }
        }
        reads
    };
    let (few, many) = (read(10, Some(5)), read(files, Some(5)));
    for (few, many) in few.iter().zip(&many) {
        eprintln!("--limit 5, 10 projects {few:?}, 1,000 projects {many:?}");
        let (confirmed, sort, reverse, _, _) = few;
        for ((names_few, nodes_few), (names, nodes)) in [(few.3, many.3), (few.4, many.4)] {
            // The pass reads each entry's name once (four entries a
            // project with its marker, three without) and its entry a few
            // times; placing a row beside the others costs a name and a few
            // entries more. A path for each is 102 names and 102 entries.
            assert!(
                names <= names_few + 6 * (files - 10),
                "{confirmed} {sort:?} reverse={reverse}: {names} names over {files}, {names_few} over 10"
            );
            assert!(
                nodes <= nodes_few + 12 * (files - 10),
                "{confirmed} {sort:?} reverse={reverse}: {nodes} entries over {files}, {nodes_few} over 10"
            );
        }
    }
    for (confirmed, sort, reverse, each, grouped) in read(files, None) {
        eprintln!(
            "--all, 1,000 projects: {confirmed} {sort:?} reverse={reverse} {each:?} {grouped:?}"
        );
        // The pass's names (four entries a project, and the chain's), each
        // row's own name, and the chain's names once for the order and once
        // for the rows, with a few for each row to spare.
        let bound = 1 + levels + 4 * files + 4 * (levels + 2) + 8 * files;
        for (names, _) in [each, grouped] {
            assert!(
                names <= bound,
                "{confirmed} {sort:?} reverse={reverse}: --all read {names} names, more than {bound}"
            );
        }
    }
}

/// P5-SEC-19: the paths `caches` and `caches --by-project` hold, each
/// row's, its project's and a project's caches', are built at their exact
/// lengths, whatever the limit, and a project's caches hold only the part
/// of their paths below the project's.
#[test]
fn p5_sec_19_caches_build_paths_at_their_exact_length() {
    let tree = tied_projects_broom(20, true);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from(CHAIN_ROOT));
    let vendored = Caches::vendored();
    for limit in [None, Some(3)] {
        let q = CachesQuery {
            limit,
            ..query(&vendored, &nothing_above)
        };
        for row in caches(&view, &q).entries {
            assert_eq!(row.path_bytes.capacity(), row.path_bytes.len());
            assert_eq!(row.project_bytes.capacity(), row.project_bytes.len());
        }
        for (path, listed) in super::project_rows(&view, &q).projects {
            let path = path.unwrap();
            assert_eq!(path.capacity(), path.len());
            for (shared, rest) in listed.largest {
                assert_eq!(shared, path.len());
                assert_eq!(rest.capacity(), rest.len());
            }
        }
    }
}

/// The levels of [`deep_tied_projects`]' chain: more than the index
/// reader keeps of its entries, so that a climb of it reads the scan's
/// rows afresh.
const DEEP_TIED: u32 = 8_200;

/// A saved scan, written under `dir`, of a chain of [`DEEP_TIED`]
/// directories of one-byte names below [`CHAIN_ROOT`], and at its bottom
/// `n` projects, `p000000`, …, each a `package.json` beside a
/// `node_modules` holding a file of one byte: projects and caches of one
/// size.
fn deep_tied_projects(dir: &Path, n: u32) -> PathBuf {
    let mut events = vec![chain_entry(b"t", 0, Some(0), 0)];
    for level in 0..DEEP_TIED {
        events.push(chain_entry(b"d", level, Some(level + 1), 0));
    }
    let mut next = DEEP_TIED + 1;
    for i in 0..n {
        let project = next;
        let cache = next + 1;
        next += 2;
        events.push(chain_entry(
            format!("p{i:06}").as_bytes(),
            DEEP_TIED,
            Some(project),
            0,
        ));
        events.push(chain_entry(b"package.json", project, None, 0));
        events.push(chain_entry(b"node_modules", project, Some(cache), 0));
        events.push(chain_entry(b"x", cache, None, 1));
    }
    written(dir, events)
}

/// P5-SEC-19: `caches --by-project` and `caches`, of a saved scan of 50
/// projects of one size at the bottom of a chain of 8,200 directories,
/// deeper than the index reader keeps, `--limit 5` with and without their
/// markers (`--loose`) and the whole list, read no more names and entries
/// than of one such project, but for a few for each project more: a climb
/// of the chain for each project or cache that ties is 8,200 names and
/// 8,200 entries.
#[test]
fn p5_sec_19_caches_of_tied_projects_below_a_deep_chain_climb_it_once() {
    let env = TestEnv::new();
    let vendored = Caches::vendored();
    let n = 50;
    let work = |n: u32| {
        let index =
            Index::open(&deep_tied_projects(&env.tmp_dir().join(format!("n{n}")), n)).unwrap();
        let counted = NamesRead::new(&index);
        let mut reads = Vec::new();
        for (loose, limit) in [(false, Some(5)), (true, Some(5)), (false, None)] {
            let q = CachesQuery {
                loose,
                limit,
                ..query(&vendored, &nothing_above)
            };
            let grouped = projects(&counted, &q);
            reads.push(counted.take_reads());
            assert_eq!(grouped.total_count, u64::from(n));
            assert_eq!(
                grouped.entries.len(),
                limit.unwrap_or(usize::MAX).min(n as usize)
            );
            let root = grouped.entries[0].project_root.as_deref().unwrap();
            assert!(root.ends_with("/d/p000000"), "{}", &root[root.len() - 20..]);
            let each = caches(&counted, &q);
            reads.push(counted.take_reads());
            assert_eq!(each.total_count, u64::from(n));
            assert!(each.entries[0].path.ends_with("/d/p000000/node_modules"));
        }
        reads
    };
    let (one, many) = (work(1), work(n));
    eprintln!("names and entries read, 1 project {one:?}, {n} projects {many:?}");
    for (one, many) in one.iter().zip(&many) {
        // The pass reads each project's four entries, and the rows each a
        // few; to place a project beside the others costs a name and a few
        // entries more, where a path's climb is 16,402. Tied rows are
        // ordered by one climb of the chain for all of them (the whole list
        // spells their paths, and its rows spell them again), where one
        // project has none to order.
        let chain = 2 * (DEEP_TIED as usize + 1);
        let bound = one + chain + 40 * (n as usize - 1);
        assert!(
            *many <= bound,
            "{many} names and entries over {n} projects, more than {bound}"
        );
    }
}

/// P5-SEC-19: `caches` and `caches --by-project` of a scan whose root
/// is `/` spell each path with one `/` between its names: the root's own
/// `/` is not doubled.
#[test]
fn p5_sec_19_caches_of_a_scan_of_the_root_spell_one_slash() {
    let mut tree = MemProvider::new("/");
    tree.file("alpha/package.json", 0)
        .file("alpha/node_modules/x", 4096)
        .file("beta/gamma/Cargo.toml", 0)
        .file("beta/gamma/target/y", 8192)
        .file("node_modules/z", 4096)
        .file("package.json", 0);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/"));
    let vendored = Caches::vendored();
    for limit in [None, Some(2)] {
        let q = CachesQuery {
            limit,
            ..query(&vendored, &nothing_above)
        };
        let each: Vec<(String, Option<String>)> = caches(&view, &q)
            .entries
            .into_iter()
            .map(|e| (e.path, e.project_root))
            .collect();
        let all = [
            ("/beta/gamma/target", Some("/beta/gamma")),
            ("/alpha/node_modules", Some("/alpha")),
            ("/node_modules", Some("/")),
        ];
        let expected: Vec<(String, Option<String>)> = all
            .iter()
            .take(limit.unwrap_or(all.len()))
            .map(|(p, r)| ((*p).to_owned(), r.map(str::to_owned)))
            .collect();
        assert_eq!(each, expected, "limit {limit:?}");
        let grouped: Vec<(Option<String>, Vec<String>)> = projects(&view, &q)
            .entries
            .into_iter()
            .map(|p| (p.project_root, p.caches))
            .collect();
        // Projects of equal sizes by path: `/` before `/alpha`.
        let by_project = [
            ("/beta/gamma", "/beta/gamma/target"),
            ("/", "/node_modules"),
            ("/alpha", "/alpha/node_modules"),
        ];
        let expected: Vec<(Option<String>, Vec<String>)> = by_project
            .iter()
            .take(limit.unwrap_or(by_project.len()))
            .map(|(r, p)| (Some((*r).to_owned()), vec![(*p).to_owned()]))
            .collect();
        assert_eq!(grouped, expected, "limit {limit:?}");
    }
}

/// The levels of [`zigzag_spine`]'s chain.
const ZIGZAG: usize = 400;

/// A chain of [`ZIGZAG`] directories of one-byte names below
/// [`CHAIN_ROOT`], each a project: a `package.json` beside a
/// `node_modules` holding a file, or with `caches` more than one, beside
/// that many directories `s000`, `s001`, … each holding such a
/// `node_modules`, all of one size. The size ranks the projects by depth
/// in zigzag order, the deepest first, then the shallowest, then the
/// second deepest, …; with `pairs`, the two projects ranked one after the
/// other are of one size, so that every key ties and its rows lie far
/// apart. The depths of the projects, in that order.
fn zigzag_spine(pairs: bool, caches: usize) -> (MemProvider, Vec<usize>) {
    let levels = ZIGZAG;
    let mut tree = MemProvider::new(CHAIN_ROOT);
    let depths: Vec<usize> = (0..levels)
        .map(|rank| {
            if rank % 2 == 0 {
                levels - rank / 2
            } else {
                1 + rank / 2
            }
        })
        .collect();
    for (rank, &depth) in depths.iter().enumerate() {
        let blocks = if pairs {
            levels - rank / 2 * 2
        } else {
            levels - rank
        };
        let dir = vec!["d"; depth].join("/");
        tree.file(format!("{dir}/package.json"), 0);
        for cache in zigzag_caches(caches) {
            tree.file(format!("{dir}/{cache}/x"), blocks as u64 * 4096);
        }
    }
    (tree, depths)
}

/// The caches of each project of a [`zigzag_spine`] of `caches` caches a
/// project, below its directory, in the order of their paths.
fn zigzag_caches(caches: usize) -> Vec<String> {
    if caches == 1 {
        return vec!["node_modules".to_owned()];
    }
    (0..caches)
        .map(|at| format!("s{at:03}/node_modules"))
        .collect()
}

/// P5-SEC-19: `caches --by-project` and `caches`, over projects at every
/// depth of a chain of 400 directories, ranked in zigzag order (the
/// deepest, the shallowest, the second deepest, …), with every size apart,
/// with each size shared by two projects far apart, and with eleven caches
/// of one size in each project, of which `--by-project` lists ten (and
/// these under `--loose` too), `--limit 100` and with no limit, spell the
/// paths they list in the order of the scan, not of the ranking, and order
/// a project's caches from its directory down: beyond what they read with
/// nothing to list, they read at most a name and an entry for each
/// directory on the paths listed (twice for `caches`, which orders the rows
/// of a key by paths of its own, and builds its rows' afterwards) and a few
/// for each cache ranked. Each path spelled from the one listed before it
/// would climb about half the chain: 80,000 names and entries and more with
/// no limit; and a project's caches ordered from the root would climb the
/// chain to the project once for each project, 20,000 with 100 projects
/// listed and 80,000 with no limit.
#[test]
fn p5_sec_19_caches_spell_the_paths_they_list_in_the_scans_order() {
    let vendored = Caches::vendored();
    for (pairs, each, loose) in [
        (false, 1, false),
        (true, 1, false),
        (false, 11, false),
        (false, 11, true),
    ] {
        let (tree, depths) = zigzag_spine(pairs, each);
        let (arena, rollup) = scan(&tree);
        let view = ArenaView::new(&arena, &rollup, PathBuf::from(CHAIN_ROOT));
        let counted = NamesRead::new(&view);
        let path_of = |depth: usize| format!("{CHAIN_ROOT}{}", "/d".repeat(depth));
        let below = zigzag_caches(each);
        // The caches a project lists, and the directories on their paths
        // below the project's.
        let shown = each.min(super::PROJECT_CACHES);
        let steps = below.first().map_or(0, |c| c.split('/').count());
        let shape = format!("pairs={pairs} caches={each} loose={loose}");
        for limit in [Some(100), None] {
            let q = |limit| CachesQuery {
                loose,
                limit,
                ..query(&vendored, &nothing_above)
            };
            let listed = limit.unwrap_or(ZIGZAG);
            let depths = &depths[..listed];
            // The directories on the paths listed: the chain down to the
            // deepest project listed, and below each listed project its
            // caches'.
            let deepest = depths.iter().max().copied().unwrap_or(0);
            let dirs = deepest + listed * shown * steps;
            projects(&counted, &q(Some(0)));
            let nothing = counted.take_reads();
            let grouped = projects(&counted, &q(limit));
            let reads = counted.take_reads() - nothing;
            eprintln!(
                "{shape} limit={limit:?}: by project {reads} reads beyond {nothing}, {dirs} directories"
            );
            assert_eq!(grouped.total_count, ZIGZAG as u64);
            let roots: Vec<String> = grouped
                .entries
                .iter()
                .map(|e| e.project_root.clone().unwrap_or_default())
                .collect();
            // Within a size, the shorter path first.
            let mut expected: Vec<String> = depths.iter().map(|&d| path_of(d)).collect();
            if pairs {
                for two in expected.chunks_mut(2) {
                    two.sort();
                }
            }
            assert_eq!(roots, expected, "{shape} limit={limit:?}");
            for entry in &grouped.entries {
                let root = entry.project_root.as_deref().unwrap_or_default();
                let caches: Vec<String> = below
                    .iter()
                    .take(shown)
                    .map(|cache| format!("{root}/{cache}"))
                    .collect();
                assert_eq!(entry.caches, caches, "{shape} limit={limit:?}");
            }
            // A cache ranked in a listed project costs a few reads: its
            // entry and its parent's, to climb to the project, and a name
            // or two to place it among the others.
            let bound = 2 * dirs + 4 * listed + 6 * listed * (each - 1);
            assert!(
                reads <= bound,
                "{shape} limit={limit:?}: by project {reads} reads, more than {bound}"
            );
            caches(&counted, &q(Some(0)));
            let nothing = counted.take_reads();
            let each_listed = caches(&counted, &q(limit));
            let reads = counted.take_reads() - nothing;
            eprintln!("{shape} limit={limit:?}: caches {reads} reads beyond {nothing}");
            let paths: Vec<String> = each_listed.entries.iter().map(|e| e.path.clone()).collect();
            // Within a size, by the caches' paths: a deeper `d` before
            // the shallower `node_modules`, and a project's caches by
            // their names.
            let mut cached: Vec<String> = depths
                .iter()
                .flat_map(|&d| below.iter().map(move |c| format!("{}/{c}", path_of(d))))
                .collect();
            if pairs {
                for two in cached.chunks_mut(2) {
                    two.sort();
                }
            }
            let rows = limit.unwrap_or(cached.len()).min(cached.len());
            cached.truncate(rows);
            assert_eq!(paths, cached, "{shape} limit={limit:?}");
            // The directories on the rows' paths: the chain down to the
            // deepest listed, and each row's own below its project.
            let deepest = depths.iter().take(rows.div_ceil(each)).max().copied();
            let dirs = deepest.unwrap_or(0) + rows * steps;
            // And the entry of each cache it ranks, which `--limit 0`
            // counts without reading.
            let bound = 4 * dirs + 4 * rows + ZIGZAG * each;
            assert!(
                reads <= bound,
                "{shape} limit={limit:?}: caches {reads} reads, more than {bound}"
            );
        }
    }
}

/// P5-SEC-19: a `caches` row takes its path out of those the rows hold,
/// and does not copy it, so that the rows built while they are written
/// hold each path listed once; a row built again spells its path anew, and
/// is the same.
#[test]
fn p5_sec_19_cache_rows_take_their_paths_out() {
    let vendored = Caches::vendored();
    let mut tree = MemProvider::new("/r");
    tree.file("app/package.json", 0)
        .file("app/node_modules/x", 2 * 4096)
        .file("lib/package.json", 0)
        .file("lib/node_modules/y", 4096);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, tree.root_path().to_owned());
    let rows = super::cache_rows(&view, &query(&vendored, &nothing_above));
    assert_eq!(rows.len(), 2);
    let built: Vec<_> = (0..rows.len()).map(|at| rows.row(&view, at)).collect();
    let listed: Vec<(&str, Option<&str>)> = built
        .iter()
        .map(|e| (e.path.as_str(), e.project_root.as_deref()))
        .collect();
    assert_eq!(
        listed,
        [
            ("/r/app/node_modules", Some("/r/app")),
            ("/r/lib/node_modules", Some("/r/lib"))
        ]
    );
    let held: Vec<usize> = rows.paths.borrow().iter().map(|(p, _)| p.len()).collect();
    assert_eq!(held, [0, 0], "the rows' paths were copied, not taken");
    let again: Vec<_> = (0..rows.len()).map(|at| rows.row(&view, at)).collect();
    assert_eq!(again, built);
}

/// P5-SEC-19: `caches`, over caches of one size, each in a project of its
/// own side by side at the bottom of a chain of 300 directories, `--limit
/// 5` and `--limit 100`, orders the rows that tie without copying the
/// directories above each: under `--sort path -r` over 2,000 caches, and
/// by size over 200 whose paths are in the reverse order of their
/// projects' names, which the walk follows, each row found ranks before
/// those kept and takes the worst one's place, and the rows kept hold the
/// directories above them, shared, so ordering them writes each directory
/// once and a few ids for each row, where a copy of the chain for each row
/// took 302 ids for each.
#[test]
fn p5_sec_19_cache_ties_hold_the_directories_above_them_without_a_copy_each() {
    let vendored = Caches::vendored();
    let (levels, rising, dotted) = SIDED;
    for (rows, sort, reverse) in [
        (rising, SortKey::Path, true),
        (dotted, SortKey::Size, false),
    ] {
        let is_dotted = rows == dotted;
        let tree = sided_tree(
            levels,
            rows,
            is_dotted,
            &[("package.json", 0), ("node_modules/x", 4096)],
        );
        let (arena, rollup) = scan(&tree);
        let view = ArenaView::new(&arena, &rollup, PathBuf::from(CHAIN_ROOT));
        let bound = sided_bound(rows);
        let shape = format!("{rows} rows {sort:?} reverse={reverse}");
        for limit in [5, 100] {
            crate::query::ties::ids_written();
            let page = caches(
                &view,
                &CachesQuery {
                    sort,
                    reverse,
                    limit: Some(limit),
                    ..query(&vendored, &nothing_above)
                },
            );
            let wrote = crate::query::ties::ids_written();
            eprintln!("{shape} --limit {limit}: caches wrote {wrote} ids");
            assert_eq!(page.total_count, rows as u64, "{shape}");
            assert_eq!(page.entries.len(), limit, "{shape}");
            for (at, row) in [(0, rows - 1), (1, rows - 2)] {
                let path = sided_path(levels, row, is_dotted, "node_modules");
                assert_eq!(page.entries[at].path, path, "{shape}");
            }
            assert!(
                wrote <= bound,
                "{shape} --limit {limit}: wrote {wrote} ids, more than {bound}"
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// P5-SEC-19: two caches' paths held below their project's path, each
    /// as a count of its first bytes and the rest, are ordered as the paths
    /// spelled whole, whatever count each holds (all of them, none, some,
    /// or more than it has, which holds none) and whatever the rests hold.
    #[test]
    fn p5_sec_19_caches_below_a_project_order_as_their_whole_paths(
        above in proptest::collection::vec(prop_oneof![Just(b'/'), Just(b'.'), Just(b'a'), Just(b'b')], 0..12),
        held in proptest::collection::vec((0usize..16, proptest::collection::vec(prop_oneof![Just(b'/'), Just(b'.'), Just(b'a'), Just(b'b')], 0..6)), 2),
    ) {
        let below = |&(shared, ref rest): &(usize, Vec<u8>)| {
            let shared = match shared % 4 {
                0 => 0,
                1 | 2 => above.len(),
                _ => shared,
            };
            (shared, rest.clone())
        };
        let (a, b) = (below(&held[0]), below(&held[1]));
        let whole = |(shared, rest): &(usize, Vec<u8>)| {
            let mut path = above.get(..*shared).unwrap_or_default().to_vec();
            path.extend_from_slice(rest);
            path
        };
        prop_assert_eq!(joined_cmp(&above, &a, &b), whole(&a).cmp(&whole(&b)));
        prop_assert_eq!(joined_cmp(&above, &b, &a), whole(&b).cmp(&whole(&a)));
    }
}

// P5-CORE-22: a rule says where its markers are (`markers_in`). A name that
// is also a source folder's (`target`, `venv`, `build`, `Pods`, `vendor`) is
// a cache only beside its marker, where its tool puts it and where `scan
// --exclude-caches` looks; a name only a tool gives (`node_modules`,
// `__pycache__`, the tools' dot-directories) anywhere below its marker.

/// Each confirmed row's path, command and project.
fn confirmed(
    tree: &MemProvider,
    above: &dyn Fn(&Path, &str) -> bool,
) -> Vec<(String, &'static str, Option<String>)> {
    let vendored = Caches::vendored();
    let q = query(&vendored, above);
    let (arena, rollup) = scan(tree);
    let view = ArenaView::new(&arena, &rollup, tree.root_path().to_owned());
    caches(&view, &q)
        .entries
        .into_iter()
        .filter(|e| e.confirmed)
        .map(|e| (e.path, e.regenerable_by, e.project_root))
        .collect()
}

/// A confirmed row as [`confirmed`] lists it.
fn kept(path: &str, by: &'static str, project: &str) -> (String, &'static str, Option<String>) {
    (path.to_owned(), by, Some(project.to_owned()))
}

/// Whether `--loose` lists each of `paths` unconfirmed, as a name without
/// its marker.
fn loose_only(tree: &MemProvider, paths: &[&str]) {
    let vendored = Caches::vendored();
    let q = CachesQuery {
        loose: true,
        ..query(&vendored, &nothing_above)
    };
    let listed = rows(tree, &q);
    for path in paths {
        assert!(
            listed
                .iter()
                .any(|(p, _, project, confirmed)| p == path && project.is_none() && !confirmed),
            "{path}: {listed:?}"
        );
    }
}

#[test]
fn p5_core_22_a_crates_own_src_target_is_not_cargos_cache() {
    // The cc crate's layout: src/target/ holds its target-parsing modules.
    let mut tree = MemProvider::new("/w");
    tree.file("cc/Cargo.toml", 400)
        .file("cc/src/lib.rs", 300)
        .file("cc/src/target.rs", 300)
        .file("cc/src/target/apple.rs", 40 << 10)
        .file("cc/src/target/parser.rs", 40 << 10);
    assert_eq!(confirmed(&tree, &nothing_above), []);
    loose_only(&tree, &["/w/cc/src/target"]);
    // From inside the crate, its Cargo.toml above the path.
    let mut inside = MemProvider::new("/w/cc/src");
    inside.file("target/apple.rs", 40 << 10);
    let above = |dir: &Path, marker: &str| dir == Path::new("/w/cc") && marker == "Cargo.toml";
    assert_eq!(confirmed(&inside, &above), []);
}

#[test]
fn p5_core_22_laravels_published_vendor_folders_are_not_composers() {
    // Laravel's vendor:publish convention: views and translations the
    // developer edits and commits, and published assets.
    let mut tree = MemProvider::new("/w");
    tree.file("laravel/composer.json", 200)
        .file(
            "laravel/resources/views/vendor/mail/html/layout.blade.php",
            20 << 10,
        )
        .file(
            "laravel/resources/views/vendor/pagination/simple.blade.php",
            4 << 10,
        )
        .file("laravel/lang/vendor/backup/en/notifications.php", 4 << 10)
        .file("laravel/public/vendor/horizon/app.js", 50 << 10);
    assert_eq!(confirmed(&tree, &nothing_above), []);
    loose_only(
        &tree,
        &[
            "/w/laravel/resources/views/vendor",
            "/w/laravel/lang/vendor",
            "/w/laravel/public/vendor",
        ],
    );
}

#[test]
fn p5_core_22_a_java_package_named_build_is_not_gradles() {
    let mut tree = MemProvider::new("/w");
    tree.file("gradle-app/build.gradle", 200)
        .file(
            "gradle-app/src/main/java/com/acme/build/BuildInfo.java",
            30 << 10,
        )
        .file("kts-app/build.gradle.kts", 200)
        .file(
            "kts-app/src/main/kotlin/com/acme/build/Version.kt",
            30 << 10,
        );
    assert_eq!(confirmed(&tree, &nothing_above), []);
    loose_only(
        &tree,
        &[
            "/w/gradle-app/src/main/java/com/acme/build",
            "/w/kts-app/src/main/kotlin/com/acme/build",
        ],
    );
}

#[test]
fn p5_core_22_cmakes_scripts_build_is_not_cmakes() {
    let mut tree = MemProvider::new("/w");
    tree.file("cmake-proj/CMakeLists.txt", 200)
        .file("cmake-proj/scripts/build/toolchain.cmake", 8 << 10)
        .file("cmake-proj/tools/build/package.py", 8 << 10);
    assert_eq!(confirmed(&tree, &nothing_above), []);
    loose_only(
        &tree,
        &["/w/cmake-proj/scripts/build", "/w/cmake-proj/tools/build"],
    );
}

#[test]
fn p5_core_22_a_go_modules_checked_in_vendor_is_not_composers() {
    // A PHP repository with a Go tool whose vendored sources are checked in.
    let mut tree = MemProvider::new("/w");
    tree.file("php-repo/composer.json", 200)
        .file("php-repo/tools/gomod/go.mod", 100)
        .file("php-repo/tools/gomod/vendor/github.com/x/lib.go", 64 << 10);
    assert_eq!(confirmed(&tree, &nothing_above), []);
    loose_only(&tree, &["/w/php-repo/tools/gomod/vendor"]);
}

#[test]
fn p5_core_22_a_python_package_named_venv_is_not_a_virtualenv() {
    // A project's own subpackage named venv (as hatch's src/hatch/venv).
    let mut tree = MemProvider::new("/w");
    tree.file("hatch/pyproject.toml", 200)
        .file("hatch/src/hatch/venv/core.py", 8 << 10)
        .file("hatch/src/hatch/venv/utils.py", 4 << 10);
    assert_eq!(confirmed(&tree, &nothing_above), []);
    loose_only(&tree, &["/w/hatch/src/hatch/venv"]);
}

#[test]
fn p5_core_22_an_apps_own_pods_folder_is_not_cocoapods() {
    // An iOS app's views of a cluster's pods, in a project with a Podfile.
    let mut tree = MemProvider::new("/w");
    tree.file("ios/Podfile", 200)
        .file("ios/App/Views/Pods/PodList.swift", 8 << 10);
    assert_eq!(confirmed(&tree, &nothing_above), []);
    loose_only(&tree, &["/w/ios/App/Views/Pods"]);
}

#[test]
fn p5_core_22_cargos_target_beside_its_cargo_toml_is_kept() {
    // A crate's, and a workspace's beside the workspace's Cargo.toml, its
    // members' Cargo.toml below.
    let mut tree = MemProvider::new("/w");
    tree.file("crate/Cargo.toml", 400)
        .file("crate/src/lib.rs", 300)
        .file("crate/target/debug/crate", 2 * MIB)
        .file("ws/Cargo.toml", 400)
        .file("ws/crates/a/Cargo.toml", 300)
        .file("ws/target/release/a", MIB);
    assert_eq!(
        confirmed(&tree, &nothing_above),
        [
            kept("/w/crate/target", "cargo build", "/w/crate"),
            kept("/w/ws/target", "cargo build", "/w/ws"),
        ]
    );
}

#[test]
fn p5_core_22_composers_vendor_beside_composer_json_is_kept() {
    let mut tree = MemProvider::new("/w");
    tree.file("laravel/composer.json", 200)
        .file("laravel/vendor/autoload.php", 1 << 10)
        .file("laravel/vendor/laravel/framework/src/x.php", 3 * MIB)
        .file(
            "laravel/resources/views/vendor/mail/layout.blade.php",
            4 << 10,
        );
    assert_eq!(
        confirmed(&tree, &nothing_above),
        [kept("/w/laravel/vendor", "composer install", "/w/laravel")]
    );
}

#[test]
fn p5_core_22_gradles_build_beside_each_build_script_is_kept() {
    // The root project's and a subproject's, each beside its own script.
    let mut tree = MemProvider::new("/w");
    tree.file("app/build.gradle", 200)
        .file("app/build/libs/app.jar", 2 * MIB)
        .file("app/lib/build.gradle.kts", 200)
        .file("app/lib/build/classes/X.class", MIB);
    assert_eq!(
        confirmed(&tree, &nothing_above),
        [
            kept("/w/app/build", "gradle build", "/w/app"),
            kept("/w/app/lib/build", "gradle build", "/w/app/lib"),
        ]
    );
}

#[test]
fn p5_core_22_a_cmake_build_tree_beside_cmakelists_is_kept() {
    let mut tree = MemProvider::new("/w");
    tree.file("cmake-app/CMakeLists.txt", 200)
        .file("cmake-app/build/CMakeCache.txt", 20 << 10)
        .file("cmake-app/build/app", MIB)
        .file("cmake-app/scripts/build/toolchain.cmake", 8 << 10);
    assert_eq!(
        confirmed(&tree, &nothing_above),
        [kept("/w/cmake-app/build", "cmake --build", "/w/cmake-app")]
    );
}

#[test]
fn p5_core_22_a_venv_beside_its_project_file_is_kept() {
    let mut tree = MemProvider::new("/w");
    tree.file("py-setup/setup.py", 200)
        .file("py-setup/venv/lib/python3.12/site-packages/x.py", MIB)
        .file("py-req/requirements.txt", 100)
        .file("py-req/venv/bin/python", 2 * MIB);
    assert_eq!(
        confirmed(&tree, &nothing_above),
        [
            kept("/w/py-req/venv", "pip install", "/w/py-req"),
            kept("/w/py-setup/venv", "pip install", "/w/py-setup"),
        ]
    );
}

#[test]
fn p5_core_22_pods_beside_the_podfile_is_kept() {
    let mut tree = MemProvider::new("/w");
    tree.file("ios/Podfile", 200)
        .file("ios/Pods/Alamofire/Source/x.swift", MIB)
        .file("ios/App/Views/Pods/PodList.swift", 8 << 10);
    assert_eq!(
        confirmed(&tree, &nothing_above),
        [kept("/w/ios/Pods", "pod install", "/w/ios")]
    );
}

#[test]
fn p5_core_22_a_nested_cache_of_a_tools_own_name_is_still_found_through_an_ancestor() {
    // node_modules, __pycache__ and the tools' dot-directories are found
    // below their marker, without one of their own beside them.
    let mut tree = MemProvider::new("/w");
    tree.file("mono/package.json", 300)
        .file("mono/tools/scratch/node_modules/x/index.js", 2 * MIB)
        .file("mono/apps/web/.next/cache/x", MIB)
        .file("py/pyproject.toml", 200)
        .file("py/src/pkg/__pycache__/m.pyc", 64 << 10)
        .file("py/src/.mypy_cache/x.json", 32 << 10);
    assert_eq!(
        confirmed(&tree, &nothing_above),
        [
            kept(
                "/w/mono/tools/scratch/node_modules",
                "npm install",
                "/w/mono"
            ),
            kept("/w/mono/apps/web/.next", "npm install", "/w/mono"),
            kept("/w/py/src/pkg/__pycache__", "pip install", "/w/py"),
            kept("/w/py/src/.mypy_cache", "pip install", "/w/py"),
        ]
    );
}

#[test]
fn p5_core_22_a_saved_scan_answers_as_the_arena_with_the_rules_depths() {
    // The ecosystem cases and the caches beside them, read sparsely from a
    // saved scan and from the arena: the same rows.
    let mut tree = MemProvider::new("/w");
    tree.file("cc/Cargo.toml", 400)
        .file("cc/src/target/apple.rs", 40 << 10)
        .file("cc/target/debug/cc", MIB)
        .file("laravel/composer.json", 200)
        .file("laravel/resources/views/vendor/mail/x.blade.php", 4 << 10)
        .file("laravel/vendor/autoload.php", 1 << 10)
        .file("mono/package.json", 300)
        .file("mono/tools/scratch/node_modules/x/index.js", 2 << 10);
    let vendored = Caches::vendored();
    let env = TestEnv::new();
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/w"));
    let index = saved(&arena, &rollup, Path::new("/w"), &env.tmp_dir());
    assert!(sparse(&index, &vendored));
    for loose in [false, true] {
        let q = CachesQuery {
            loose,
            ..query(&vendored, &nothing_above)
        };
        assert_eq!(caches(&index, &q), caches(&view, &q), "loose {loose}");
        assert_eq!(projects(&index, &q), projects(&view, &q), "loose {loose}");
    }
    let q = query(&vendored, &nothing_above);
    let paths: Vec<String> = caches(&index, &q)
        .entries
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert_eq!(
        paths,
        [
            "/w/cc/target",
            "/w/mono/tools/scratch/node_modules",
            "/w/laravel/vendor"
        ]
    );
    assert!(index.failure().is_none(), "{:?}", index.failure());
}
