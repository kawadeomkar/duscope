//! P1-CLI-03: the queries on in-memory trees.

use std::borrow::Cow;
use std::cell::Cell;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::{
    Attrs, Boundary, DirId, Entry, Flags, Kind, MemProvider, NameRef, ScanEvent, Share,
    WalkOptions, walk_with,
};
use proptest::prelude::*;

use super::{
    ArenaView, ByTypeQuery, Filters, Node, SizeKind, SortKey, StaleQuery, TopQuery, TreeQuery,
    TreeView, by_type, children, globs, ranked, sort_ids, sort_siblings, stale, top, tree,
};
use crate::CoreError;
use crate::arena::Arena;
use crate::index::{IndexWriter, ScanId, ScanMeta, index_path};
use crate::rollup::{RollUp, roll_up};
use crate::rules::Classes;

thread_local! {
    /// How many names the paths built on this thread have copied, one for
    /// each level: [`TreeView::path`]'s, and the directories'
    /// `explain --clones` builds (`explain::files_under`).
    pub(super) static PATH_NAMES: Cell<usize> = const { Cell::new(0) };
}

const MIB: u64 = 1 << 20;

/// The arena and roll-up of a walk of `tree`.
fn scan(tree: &MemProvider) -> (Arena, RollUp) {
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(tree, tree.root_path(), &WalkOptions::default(), |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

fn view<'a>(arena: &'a Arena, rollup: &'a RollUp, tree: &MemProvider) -> ArenaView<'a> {
    ArenaView::new(arena, rollup, tree.root_path().to_owned())
}

/// The proposal's example: `Library` holds a `Containers` of more than 80%
/// of its bytes, `Movies` has no subdirectories.
fn home() -> MemProvider {
    let mut tree = MemProvider::new("/home");
    tree.file("Library/Containers/app/data.db", 90 * MIB)
        .file("Library/Preferences/p.plist", 2 * MIB)
        .file("Movies/a.mov", 40 * MIB)
        .file("Movies/b.mov", 10 * MIB)
        .file("dev/target/debug/bin", 30 * MIB)
        .file("dev/src/main.rs", 1 << 10)
        .file("dev/node_modules/x/index.js", 20 * MIB)
        .file("notes.txt", 1 << 10);
    tree
}

fn paths(rows: &[String]) -> Vec<&str> {
    rows.iter()
        .map(|p| p.strip_prefix("/home/").unwrap_or(p))
        .collect()
}

#[test]
fn p1_cli_03_top_lists_the_depth_frontier_with_cut_through() {
    let tree = home();
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let query = TopQuery {
        cut_through: true,
        ..TopQuery::default()
    };
    let page = top(&view, &query);
    let rows: Vec<String> = page.entries.iter().map(|e| e.path.clone()).collect();
    // Library is cut through to Containers (more than 80% of it), which is
    // cut through again to app: up to three levels.
    assert_eq!(paths(&rows), ["Library/Containers/app", "dev", "Movies"]);
    let library = &page.entries[0];
    assert_eq!(library.via, ["/home/Library", "/home/Library/Containers"]);
    assert_eq!(library.depth, 3);
    assert_eq!(page.total_count, 3);
    // Strict depth without cut-through.
    let strict = top(&view, &TopQuery::default());
    let rows: Vec<String> = strict.entries.iter().map(|e| e.path.clone()).collect();
    assert_eq!(paths(&rows), ["Library", "dev", "Movies"]);
    assert!(strict.entries.iter().all(|e| e.via.is_empty()));
    // Depth 2: the directories at depth 2, and Movies, which has none
    // below it.
    let deeper = top(
        &view,
        &TopQuery {
            depth: Some(2),
            ..TopQuery::default()
        },
    );
    let rows: Vec<String> = deeper.entries.iter().map(|e| e.path.clone()).collect();
    assert_eq!(
        paths(&rows),
        [
            "Library/Containers",
            "Movies",
            "dev/target",
            "dev/node_modules",
            "Library/Preferences",
            "dev/src"
        ]
    );
}

#[test]
fn p1_cli_03_cut_through_reproduces_the_library_containers_example() {
    // The proposal's `top ~` example: Library holds a Containers of 90% of
    // its bytes, split between two apps so neither reaches 80% of it, and
    // Movies has no subdirectory.
    let mut tree = MemProvider::new("/home");
    tree.file("Library/Containers/com.apple.mail/data.db", 5 * MIB)
        .file("Library/Containers/com.example/data.db", 4 * MIB)
        .file("Library/Preferences/p.plist", MIB)
        .file("Movies/a.mov", 5 * MIB);
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let page = top(
        &view,
        &TopQuery {
            cut_through: true,
            ..TopQuery::default()
        },
    );
    let rows: Vec<String> = page.entries.iter().map(|e| e.path.clone()).collect();
    assert_eq!(paths(&rows), ["Library/Containers", "Movies"]);
    assert_eq!(page.entries[0].via, ["/home/Library"]);
    assert_eq!(page.entries[0].depth, 2);
    assert!(page.entries[1].via.is_empty());
    // --no-cut-through keeps strict depth.
    let strict = top(&view, &TopQuery::default());
    let rows: Vec<String> = strict.entries.iter().map(|e| e.path.clone()).collect();
    assert_eq!(paths(&rows), ["Library", "Movies"]);
}

#[test]
fn p1_cli_03_top_files_and_limits() {
    let tree = home();
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let page = top(
        &view,
        &TopQuery {
            files: true,
            limit: Some(2),
            ..TopQuery::default()
        },
    );
    let rows: Vec<String> = page.entries.iter().map(|e| e.path.clone()).collect();
    assert_eq!(
        paths(&rows),
        ["Library/Containers/app/data.db", "Movies/a.mov"]
    );
    assert_eq!(page.total_count, 8);
    assert_eq!(page.entries[0].kind, "file");
    // --depth limits files too.
    let shallow = top(
        &view,
        &TopQuery {
            files: true,
            depth: Some(1),
            ..TopQuery::default()
        },
    );
    assert_eq!(shallow.total_count, 1);
}

#[test]
fn p1_cli_03_filters_apply_to_every_row() {
    let tree = home();
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let files = |filters: Filters| {
        let page = top(
            &view,
            &TopQuery {
                files: true,
                filters,
                sort: SortKey::Path,
                ..TopQuery::default()
            },
        );
        page.entries
            .iter()
            .map(|e| e.path.trim_start_matches("/home/").to_owned())
            .collect::<Vec<_>>()
    };
    let glob = globs(["*.mov"]).unwrap();
    assert_eq!(
        files(Filters {
            glob: Some(glob.clone()),
            ..Filters::default()
        }),
        ["Movies/a.mov", "Movies/b.mov"]
    );
    // --invert keeps the rest.
    assert_eq!(
        files(Filters {
            glob: Some(glob),
            invert: true,
            ..Filters::default()
        })
        .len(),
        6
    );
    let regex = regex::bytes::Regex::new(r"^dev/.*\.(rs|js)$").unwrap();
    assert_eq!(
        files(Filters {
            regex: Some(regex),
            ..Filters::default()
        }),
        ["dev/node_modules/x/index.js", "dev/src/main.rs"]
    );
    // --exclude, anchored at the root.
    assert_eq!(
        files(Filters {
            exclude: Some(globs(["/dev", "/Library/**"]).unwrap()),
            ..Filters::default()
        }),
        ["Movies/a.mov", "Movies/b.mov", "notes.txt"]
    );
    assert_eq!(
        files(Filters {
            min_size: Some(20 * MIB),
            max_size: Some(40 * MIB),
            ..Filters::default()
        }),
        [
            "Movies/a.mov",
            "dev/node_modules/x/index.js",
            "dev/target/debug/bin"
        ]
    );
    assert_eq!(
        files(Filters {
            min_depth: Some(4),
            ..Filters::default()
        }),
        [
            "Library/Containers/app/data.db",
            "dev/node_modules/x/index.js",
            "dev/target/debug/bin"
        ]
    );
    assert!(
        files(Filters {
            kinds: vec!["dir"],
            ..Filters::default()
        })
        .is_empty()
    );
}

#[test]
fn p1_cli_03_tree_lists_shares_down_to_its_depth() {
    let fixture = home();
    let (arena, rollup) = scan(&fixture);
    let view = view(&arena, &rollup, &fixture);
    let page = tree_rows(&view, 1, 0.0);
    assert_eq!(page, ["", "Library", "dev", "Movies", "notes.txt"]);
    // --min-pct leaves out small entries and what is under them.
    let page = tree_rows(&view, 3, 10.0);
    assert!(
        page.contains(&"Library/Containers/app".to_owned()),
        "{page:?}"
    );
    assert!(!page.contains(&"Library/Preferences".to_owned()));
    assert!(!page.contains(&"notes.txt".to_owned()));
    let rows = tree(
        &view,
        &TreeQuery {
            depth: Some(1),
            ..TreeQuery::default()
        },
    );
    assert!((rows.entries[0].pct_of_parent - 100.0).abs() < f64::EPSILON);
    let library = &rows.entries[1];
    assert!((library.pct_of_root - library.pct_of_parent).abs() < f64::EPSILON);
}

#[test]
fn p1_cli_03_tree_limit_keeps_the_shallowest_rows() {
    let fixture = home();
    let (arena, rollup) = scan(&fixture);
    let view = view(&arena, &rollup, &fixture);
    let rows = |limit| {
        let page = tree(
            &view,
            &TreeQuery {
                depth: Some(3),
                limit: Some(limit),
                ..TreeQuery::default()
            },
        );
        let rows: Vec<String> = page
            .entries
            .iter()
            .map(|e| {
                e.path
                    .trim_start_matches("/home")
                    .trim_start_matches('/')
                    .to_owned()
            })
            .collect();
        (rows, page.total_count)
    };
    // Every row of depth 1 before any below it, not the first subtree
    // whole.
    let (four, total) = rows(4);
    assert_eq!(four, ["", "Library", "dev", "Movies"]);
    assert_eq!(total, 17);
    // A deeper row comes with its parent, and the rows stay in tree order.
    let (seven, _) = rows(7);
    assert_eq!(
        seven,
        [
            "",
            "Library",
            "Library/Containers",
            "Library/Preferences",
            "dev",
            "Movies",
            "notes.txt"
        ]
    );
    assert!(rows(0).0.is_empty());
}

fn tree_rows(view: &ArenaView<'_>, depth: u32, min_pct: f64) -> Vec<String> {
    tree(
        view,
        &TreeQuery {
            depth: Some(depth),
            min_pct,
            ..TreeQuery::default()
        },
    )
    .entries
    .iter()
    .map(|e| {
        e.path
            .trim_start_matches("/home")
            .trim_start_matches('/')
            .to_owned()
    })
    .collect()
}

#[test]
fn p1_cli_03_by_type_lets_directory_rules_win() {
    let mut tree = MemProvider::new("/p");
    tree.file("app/node_modules/pkg/logo.png", 5 * MIB)
        .file("app/node_modules/pkg/index.js", MIB)
        .file("photos/a.jpg", 3 * MIB)
        .file("photos/b.HEIC", 2 * MIB)
        .file("src/main.rs", 100 << 10)
        .file("backup.tar.gz", 4 * MIB)
        .file("Makefile", 1 << 10)
        .file("weird.qqq", 1 << 10);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/p"));
    let classes = Classes::vendored();
    let page = by_type(
        &view,
        &ByTypeQuery {
            classes: &classes,
            examples: 2,
            filters: Filters::default(),
            limit: None,
            size: SizeKind::Apparent,
            sort: SortKey::Size,
            reverse: false,
        },
    );
    let summary: Vec<(&str, u64, u64)> = page
        .entries
        .iter()
        .map(|e| (e.class, e.apparent_bytes, e.file_count))
        .collect();
    assert_eq!(
        summary,
        [
            // node_modules is code: its png counts as code.
            ("code", 6 * MIB + (100 << 10), 3),
            ("media", 5 * MIB, 2),
            ("archives", 4 * MIB, 1),
            // A name without an extension (no mode collected) and an
            // unknown extension are other, last.
            ("other", 2 << 10, 2),
        ]
    );
    let media = &page.entries[1];
    assert_eq!(
        media
            .largest
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        ["/p/photos/a.jpg", "/p/photos/b.HEIC"]
    );
    // --limit caps the classes, `other` still last when it fits.
    let page = by_type(
        &view,
        &ByTypeQuery {
            classes: &classes,
            examples: 0,
            filters: Filters::default(),
            limit: Some(1),
            size: SizeKind::Apparent,
            sort: SortKey::Size,
            reverse: false,
        },
    );
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.total_count, 4);
    assert!(page.entries[0].largest.is_empty());
}

#[test]
fn p1_cli_03_by_type_sorts_by_its_sort_key() {
    // media is the largest class, code has the most files, archives the
    // newest file; `other` is larger and newer than all and stays last.
    let file = |name: &str, bytes: u64, mtime_ns: i64| Entry {
        apparent: bytes,
        allocated: bytes,
        mtime_ns,
        ..entry(name, 0, Kind::File)
    };
    let (arena, rollup) = stream(vec![
        Entry {
            dir: Some(DirId::new(0)),
            ..entry("r", 0, Kind::Dir)
        },
        file("a.jpg", 9 * MIB, 5),
        file("a.rs", MIB, 1),
        file("b.rs", MIB, 2),
        file("c.rs", MIB, 3),
        file("d.tar.gz", 2 * MIB, 9),
        file("e.zip", MIB / 2, 4),
        file("x.qqq", 50 * MIB, 10),
    ]);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
    let classes = Classes::vendored();
    let order = |sort, reverse| {
        let page = by_type(
            &view,
            &ByTypeQuery {
                classes: &classes,
                examples: 0,
                filters: Filters::default(),
                limit: None,
                size: SizeKind::Allocated,
                sort,
                reverse,
            },
        );
        page.entries.iter().map(|e| e.class).collect::<Vec<_>>()
    };
    assert_eq!(
        order(SortKey::Size, false),
        ["media", "code", "archives", "other"]
    );
    assert_eq!(
        order(SortKey::Size, true),
        ["archives", "code", "media", "other"]
    );
    assert_eq!(
        order(SortKey::Count, false),
        ["code", "archives", "media", "other"]
    );
    assert_eq!(
        order(SortKey::Mtime, false),
        ["archives", "media", "code", "other"]
    );
    assert_eq!(
        order(SortKey::Path, false),
        ["archives", "code", "media", "other"]
    );
    assert_eq!(
        order(SortKey::Path, true),
        ["media", "code", "archives", "other"]
    );
}

#[test]
fn p1_cli_03_stale_lists_large_files_past_the_cutoff_and_atime_needs_full_attrs() {
    let tree = home();
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    // MemProvider's times are 2026-10-22T00:00:00Z.
    let day = 86_400_000_000_000i64;
    let times = 1_792_627_200_000_000_000i64;
    let query = |now: i64, older: i64| StaleQuery {
        now,
        older_than: older,
        min_size: 10 * MIB,
        ..StaleQuery::default()
    };
    // Ten days later, older than a week: the files of 10 MiB or more.
    let page = stale(&view, &query(times + 10 * day, 7 * day)).unwrap();
    assert_eq!(page.total_count, 5);
    assert_eq!(page.entries[0].mtime, "2026-10-22T00:00:00Z");
    assert_eq!(page.entries[0].atime, None);
    // Older than a month: none yet.
    assert_eq!(
        stale(&view, &query(times + 10 * day, 30 * day))
            .unwrap()
            .total_count,
        0
    );
    // --atime on a basic scan.
    let atime = StaleQuery {
        atime: true,
        ..query(times + 10 * day, 7 * day)
    };
    assert!(matches!(
        stale(&view, &atime),
        Err(CoreError::AttrsNotCollected(_))
    ));
}

#[test]
fn p1_cli_03_sort_keys_and_reverse() {
    let tree = home();
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let order = |sort, reverse| {
        let page = top(
            &view,
            &TopQuery {
                sort,
                reverse,
                ..TopQuery::default()
            },
        );
        page.entries
            .iter()
            .map(|e| e.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(order(SortKey::Size, false), ["Library", "dev", "Movies"]);
    assert_eq!(order(SortKey::Size, true), ["Movies", "dev", "Library"]);
    assert_eq!(order(SortKey::Path, false), ["Library", "Movies", "dev"]);
    assert_eq!(order(SortKey::Count, false), ["dev", "Library", "Movies"]);
    assert_eq!(
        SortKey::Size.describe(SizeKind::Allocated, false),
        "allocated_desc"
    );
    assert_eq!(
        SortKey::Path.describe(SizeKind::Allocated, true),
        "path_desc"
    );
}

/// An entry of a synthetic stream: 1000 bytes, 4096 on disk.
fn entry(name: &str, parent: u32, kind: Kind) -> Entry {
    Entry {
        name: NameRef::from(name),
        parent: DirId::new(parent),
        dir: None,
        kind,
        apparent: 1000,
        allocated: 4096,
        mtime_ns: 0,
        ctime_ns: 0,
        nlink: 1,
        dev: 7,
        ino: 0,
        mnt_id: 7,
        share: Share::None,
        boundary: Boundary::None,
        flags: Flags::empty(),
        full: None,
    }
}

/// The arena and roll-up of a synthetic stream.
fn stream(entries: Vec<Entry>) -> (Arena, RollUp) {
    let mut arena = Arena::new(Attrs::Basic);
    for e in entries {
        arena.push(ScanEvent::Entry(e)).unwrap();
    }
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

#[test]
fn p1_cli_03_a_file_root_is_its_own_row() {
    let (arena, rollup) = stream(vec![entry("f.txt", 0, Kind::File)]);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r/f.txt"));
    let root = view.node(0);
    assert_eq!((root.depth, root.parent, root.allocated), (0, 0, 4096));
    let files = top(
        &view,
        &TopQuery {
            files: true,
            ..TopQuery::default()
        },
    );
    assert_eq!(files.total_count, 1);
    assert_eq!(files.entries[0].path, "/r/f.txt");
    assert_eq!(top(&view, &TopQuery::default()).total_count, 0);
    assert_eq!(tree(&view, &TreeQuery::default()).total_count, 1);
}

#[test]
fn p1_cli_03_shared_bytes_count_once_in_tree_and_by_type() {
    let dir = |name: &str, parent, id| Entry {
        dir: Some(DirId::new(id)),
        apparent: 0,
        allocated: 0,
        ..entry(name, parent, Kind::Dir)
    };
    let link = |name: &str, parent| Entry {
        nlink: 2,
        ino: 99,
        share: Share::Hardlink,
        ..entry(name, parent, Kind::File)
    };
    let clone = |name: &str, parent| Entry {
        share: Share::Clone(5),
        flags: Flags::MAY_SHARE | Flags::SHARES_ALL,
        ..entry(name, parent, Kind::File)
    };
    // a/x.txt and b/x.txt are one inode; a/c.txt and b/c.txt one clone
    // group: b's are charged at a's.
    let (arena, rollup) = stream(vec![
        dir("r", 0, 0),
        dir("a", 0, 1),
        dir("b", 0, 2),
        link("x.txt", 1),
        clone("c.txt", 1),
        link("x.txt", 2),
        clone("c.txt", 2),
    ]);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
    let root = view.node(0);
    assert_eq!((root.allocated, root.apparent), (2 * 4096, 3 * 1000));
    let classes = Classes::vendored();
    for size in [SizeKind::Allocated, SizeKind::Apparent] {
        let page = by_type(
            &view,
            &ByTypeQuery {
                classes: &classes,
                examples: 3,
                filters: Filters::default(),
                limit: None,
                size,
                sort: SortKey::Size,
                reverse: false,
            },
        );
        // The classes add up to the root: the later link not at all, the
        // uncharged clone with its apparent bytes and as a file.
        let sum =
            |f: fn(&crate::envelope::ByTypeEntry) -> u64| page.entries.iter().map(f).sum::<u64>();
        assert_eq!(sum(|e| e.allocated_bytes), root.allocated);
        assert_eq!(sum(|e| e.apparent_bytes), root.apparent);
        assert_eq!(sum(|e| e.file_count), 3);
        // Within a directory, the shares add up to at most 100%.
        let page = tree(
            &view,
            &TreeQuery {
                size,
                ..TreeQuery::default()
            },
        );
        let b: Vec<(String, f64)> = page
            .entries
            .iter()
            .filter(|e| e.path.starts_with("/r/b/"))
            .map(|e| (e.name.clone(), e.pct_of_parent))
            .collect();
        let expected = match size {
            SizeKind::Allocated => [("c.txt".to_owned(), 0.0), ("x.txt".to_owned(), 0.0)],
            SizeKind::Apparent => [("c.txt".to_owned(), 100.0), ("x.txt".to_owned(), 0.0)],
        };
        assert_eq!(b, expected, "{size:?}");
    }
}

#[test]
fn p1_cli_03_stale_needs_both_the_mtime_and_the_ctime_old() {
    let year = 365 * 86_400_000_000_000i64;
    let now = 60 * year;
    let (old, recent) = (now - 3 * year, now - 86_400_000_000_000);
    let file = |name: &str, mtime_ns, ctime_ns| Entry {
        mtime_ns,
        ctime_ns,
        ..entry(name, 0, Kind::File)
    };
    let (arena, rollup) = stream(vec![
        Entry {
            dir: Some(DirId::new(0)),
            ..entry("r", 0, Kind::Dir)
        },
        file("both-old", old, old),
        file("changed-lately", old, recent),
        file("modified-lately", recent, old),
        file("both-recent", recent, recent),
    ]);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
    let page = stale(
        &view,
        &StaleQuery {
            now,
            older_than: year,
            ..StaleQuery::default()
        },
    )
    .unwrap();
    let names: Vec<&str> = page.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["both-old"]);
}

#[test]
fn p1_cli_03_filters_judge_the_row_top_lists() {
    let tree = home();
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let rows = |filters: Filters| {
        let page = top(
            &view,
            &TopQuery {
                cut_through: true,
                filters,
                ..TopQuery::default()
            },
        );
        page.entries
            .iter()
            .map(|e| e.path.strip_prefix("/home/").unwrap_or(&e.path).to_owned())
            .collect::<Vec<_>>()
    };
    // The rows are Library/Containers/app (cut through from Library, at
    // depth 3), dev and Movies (depth 1). --glob, --min-depth and
    // --min-size judge those rows, not the directories they stand for.
    let glob = |pattern: &str| Filters {
        glob: Some(globs([pattern]).unwrap()),
        ..Filters::default()
    };
    assert_eq!(rows(glob("app")), ["Library/Containers/app"]);
    assert!(rows(glob("Library")).is_empty());
    assert_eq!(rows(glob("/Library/**")), ["Library/Containers/app"]);
    let deep = Filters {
        min_depth: Some(2),
        ..Filters::default()
    };
    assert_eq!(rows(deep), ["Library/Containers/app"]);
    let shallow = Filters {
        max_depth: Some(1),
        ..Filters::default()
    };
    assert_eq!(rows(shallow), ["dev", "Movies"]);
    let large = Filters {
        min_size: Some(91 * MIB),
        ..Filters::default()
    };
    assert!(rows(large).is_empty());
    // Cut-through stops above a directory --exclude leaves out.
    let exclude = Filters {
        exclude: Some(globs(["app"]).unwrap()),
        ..Filters::default()
    };
    assert_eq!(rows(exclude), ["Library/Containers", "dev", "Movies"]);
}

#[test]
fn p1_cli_03_by_type_examples_carry_their_names() {
    use std::os::unix::ffi::OsStrExt;
    let mut tree = MemProvider::new("/p");
    tree.file("photos/a.jpg", 3 * MIB).file(
        Path::new(std::ffi::OsStr::from_bytes(b"photos/caf\xe9.jpg")),
        2 * MIB,
    );
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/p"));
    let classes = Classes::vendored();
    let page = by_type(
        &view,
        &ByTypeQuery {
            classes: &classes,
            examples: 2,
            filters: Filters::default(),
            limit: None,
            size: SizeKind::Apparent,
            sort: SortKey::Size,
            reverse: false,
        },
    );
    let examples = &page.entries[0].largest;
    assert_eq!(examples[0].name, "a.jpg");
    assert_eq!(examples[0].name_raw, None);
    assert_eq!(examples[1].name, "caf\u{fffd}.jpg");
    assert_eq!(examples[1].name_raw.as_deref(), Some("Y2Fm6S5qcGc="));
}

#[test]
fn p1_cli_03_a_directory_rule_above_the_root_applies_below_it() {
    let mut tree = MemProvider::new("/p");
    tree.file("logo.png", 5 * MIB).file("index.js", MIB);
    let (arena, rollup) = scan(&tree);
    // Scanned as a package inside node_modules: everything is code.
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/w/node_modules/pkg"));
    let classes = Classes::vendored();
    let page = by_type(
        &view,
        &ByTypeQuery {
            classes: &classes,
            examples: 0,
            filters: Filters::default(),
            limit: None,
            size: SizeKind::Apparent,
            sort: SortKey::Size,
            reverse: false,
        },
    );
    let summary: Vec<(&str, u64)> = page
        .entries
        .iter()
        .map(|e| (e.class, e.file_count))
        .collect();
    assert_eq!(summary, [("code", 2)]);
}

#[test]
fn p1_cli_03_reverse_keeps_ties_in_path_order() {
    let mut tree = MemProvider::new("/t");
    tree.file("b/f", MIB).file("a/f", MIB).file("c/f", MIB);
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let order = |sort, reverse| {
        top(
            &view,
            &TopQuery {
                sort,
                reverse,
                ..TopQuery::default()
            },
        )
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect::<Vec<_>>()
    };
    assert_eq!(order(SortKey::Size, false), ["a", "b", "c"]);
    assert_eq!(order(SortKey::Size, true), ["a", "b", "c"]);
    assert_eq!(order(SortKey::Path, true), ["c", "b", "a"]);
}

#[test]
fn p1_cli_03_globs_refuse_empty_patterns_and_anchor_dot_slash() {
    for pattern in ["", "/", "//", ".", "./"] {
        assert!(globs([pattern]).is_err(), "{pattern:?}");
    }
    for pattern in ["/x", "./x", "//x"] {
        let set = globs([pattern]).unwrap();
        assert!(set.is_match("x") && !set.is_match("y/x"), "{pattern:?}");
    }
    assert!(globs(["x"]).unwrap().is_match("y/x"));
}

/// A view that answers names, paths and subdirectories with owned values
/// from methods of its own, as the index does: the queries reach them
/// through `name`, `path` and `child_dirs` alone.
struct NamelessNodes<'a>(ArenaView<'a>);

impl TreeView for NamelessNodes<'_> {
    fn len(&self) -> u32 {
        self.0.len()
    }

    fn node(&self, id: u32) -> Node {
        self.0.node(id)
    }

    fn root_path(&self) -> &Path {
        self.0.root_path()
    }

    fn full_attrs(&self) -> bool {
        self.0.full_attrs()
    }

    fn name(&self, id: u32) -> Cow<'_, [u8]> {
        Cow::Owned(self.0.name(id).into_owned())
    }

    fn path(&self, id: u32) -> Vec<u8> {
        self.0.path(id)
    }

    fn child_dirs(&self, dir: u32) -> Vec<(u32, u32)> {
        self.0.child_dirs(dir)
    }
}

#[test]
fn p1_cli_03_queries_read_names_and_paths_through_the_view() {
    let fixture = home();
    let (arena, rollup) = scan(&fixture);
    let view = view(&arena, &rollup, &fixture);
    // The defaults, on the arena.
    let id_of = |name: &[u8]| (0..view.len()).find(|&id| &*view.name(id) == name).unwrap();
    let app = id_of(b"app");
    assert_eq!(view.path(app), b"Library/Containers/app");
    assert_eq!(&*view.name(app), b"app");
    let subdirs = view.child_dirs(0);
    let names: Vec<Vec<u8>> = subdirs.iter().map(|&(id, _)| view.path(id)).collect();
    assert_eq!(names, [&b"Library"[..], b"Movies", b"dev"]);
    assert!(
        subdirs
            .iter()
            .all(|&(id, last)| last == view.node(id).last_id)
    );
    assert!(view.child_dirs(id_of(b"notes.txt")).is_empty());
    assert!(view.child_dirs(app).is_empty());
    // The queries give the same rows through a view that keeps names out
    // of its nodes.
    let nameless = NamelessNodes(ArenaView::new(
        &arena,
        &rollup,
        fixture.root_path().to_owned(),
    ));
    let glob = Filters {
        glob: Some(globs(["*.mov", "app"]).unwrap()),
        ..Filters::default()
    };
    for q in [
        TopQuery {
            cut_through: true,
            ..TopQuery::default()
        },
        TopQuery {
            depth: Some(2),
            sort: SortKey::Path,
            ..TopQuery::default()
        },
        TopQuery {
            files: true,
            filters: glob.clone(),
            ..TopQuery::default()
        },
    ] {
        assert_eq!(top(&view, &q), top(&nameless, &q));
    }
    let q = TreeQuery {
        depth: Some(4),
        filters: glob,
        ..TreeQuery::default()
    };
    assert_eq!(tree(&view, &q), tree(&nameless, &q));
    let day = 86_400_000_000_000i64;
    let q = StaleQuery {
        now: 1_792_627_200_000_000_000 + 10 * day,
        older_than: 7 * day,
        min_size: MIB,
        ..StaleQuery::default()
    };
    assert_eq!(stale(&view, &q).unwrap(), stale(&nameless, &q).unwrap());
}

#[test]
fn p1_cli_03_ranking_under_a_limit_matches_the_full_sort() {
    // Sizes from a small set and one time everywhere: many ties, which
    // the paths break.
    let mut tree = MemProvider::new("/t");
    let sizes = [MIB, 2 * MIB, MIB, 3 * MIB, 2 * MIB];
    for i in 0..60usize {
        tree.file(format!("d{}/f{:02}", i % 7, (i * 37) % 60), sizes[i % 5]);
    }
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let all: Vec<u32> = (0..view.len()).collect();
    let size = SizeKind::Allocated;
    for key in [SortKey::Size, SortKey::Count, SortKey::Mtime, SortKey::Path] {
        for reverse in [false, true] {
            let mut sorted = all.clone();
            sort_ids(&view, &mut sorted, key, size, reverse);
            for limit in 0..=all.len() + 1 {
                let expected = &sorted[..limit.min(sorted.len())];
                // The order the candidates come in does not matter.
                for candidates in [all.clone(), all.iter().rev().copied().collect()] {
                    let (kept, total) = ranked(&view, candidates, key, size, reverse, Some(limit));
                    assert_eq!(total, all.len() as u64);
                    assert_eq!(kept, expected, "{key:?} reverse={reverse} limit={limit}");
                }
            }
            let (every, _) = ranked(&view, all.iter().copied(), key, size, reverse, None);
            assert_eq!(every, sorted);
        }
    }
}

#[test]
fn p5_cli_01_rows_under_a_non_utf8_directory_carry_path_raw() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    use crate::envelope::base64;
    // A directory whose name is not UTF-8 holding a file whose name is:
    // the file's own name needs no raw form, its path does.
    let mut tree = MemProvider::new("/p");
    tree.file(Path::new(OsStr::from_bytes(b"d\xff/inside.txt")), 3 * MIB)
        .file("ok/a.txt", 2 * MIB);
    let (arena, rollup) = scan(&tree);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/p"));
    let raw = base64(b"/p/d\xff/inside.txt");
    let dir_raw = base64(b"/p/d\xff");
    // (path, name_raw, path_raw) of each row.
    let fields = |path: &str, name_raw: &Option<String>, path_raw: &Option<String>| {
        (path.to_owned(), name_raw.clone(), path_raw.clone())
    };
    let files = TopQuery {
        files: true,
        ..TopQuery::default()
    };
    let rows: Vec<_> = top(&view, &files)
        .entries
        .iter()
        .map(|e| fields(&e.path, &e.name_raw, &e.path_raw))
        .collect();
    assert_eq!(
        rows,
        [
            (
                "/p/d\u{fffd}/inside.txt".to_owned(),
                None,
                Some(raw.clone())
            ),
            ("/p/ok/a.txt".to_owned(), None, None),
        ]
    );
    let dirs: Vec<_> = top(&view, &TopQuery::default())
        .entries
        .iter()
        .map(|e| fields(&e.path, &e.name_raw, &e.path_raw))
        .collect();
    assert_eq!(
        dirs,
        [
            (
                "/p/d\u{fffd}".to_owned(),
                Some(base64(b"d\xff")),
                Some(dir_raw.clone())
            ),
            ("/p/ok".to_owned(), None, None),
        ]
    );
    let tree_rows: Vec<_> = super::tree(&view, &TreeQuery::default())
        .entries
        .iter()
        .map(|e| (e.path.clone(), e.path_raw.clone()))
        .collect();
    assert!(
        tree_rows.contains(&("/p".to_owned(), None)),
        "{tree_rows:?}"
    );
    assert!(
        tree_rows.contains(&("/p/d\u{fffd}/inside.txt".to_owned(), Some(raw.clone()))),
        "{tree_rows:?}"
    );
    assert!(tree_rows.contains(&("/p/ok/a.txt".to_owned(), None)));
    let old = StaleQuery {
        now: i64::MAX / 2,
        older_than: 0,
        ..StaleQuery::default()
    };
    let stale_rows: Vec<_> = stale(&view, &old)
        .unwrap()
        .entries
        .iter()
        .map(|e| (e.path.clone(), e.path_raw.clone()))
        .collect();
    assert_eq!(
        stale_rows,
        [
            ("/p/d\u{fffd}/inside.txt".to_owned(), Some(raw.clone())),
            ("/p/ok/a.txt".to_owned(), None),
        ]
    );
    let classes = Classes::vendored();
    let page = by_type(
        &view,
        &ByTypeQuery {
            classes: &classes,
            examples: 2,
            filters: Filters::default(),
            limit: None,
            size: SizeKind::Apparent,
            sort: SortKey::Size,
            reverse: false,
        },
    );
    let examples: Vec<_> = page
        .entries
        .iter()
        .flat_map(|e| &e.largest)
        .map(|e| (e.path.clone(), e.path_raw.clone()))
        .collect();
    assert_eq!(
        examples,
        [
            ("/p/d\u{fffd}/inside.txt".to_owned(), Some(raw)),
            ("/p/ok/a.txt".to_owned(), None),
        ]
    );
    // In the JSON a valid path carries no path_raw at all.
    let json = serde_json::to_value(&page.entries[0].largest[1]).unwrap();
    assert!(json.get("path_raw").is_none(), "{json}");
}

/// P5-SEC-08: a tool call stopped (cancelled, past its deadline, or its
/// client gone) matches no more of its globs, whose answer has gone:
/// `--glob` keeps no row, and `--exclude` leaves out every path. A call
/// still running, or a shell, matches them.
#[test]
fn p5_sec_08_a_stopped_call_matches_no_more_of_its_globs() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let tree = home();
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let last = view.node(0).last_id;
    let mov = (0..=last)
        .find(|&id| view.name(id).as_ref() == b"a.mov")
        .map(|id| view.node(id))
        .unwrap();
    let glob = Filters {
        glob: Some(globs(["*.mov"]).unwrap()),
        ..Filters::default()
    };
    let exclude = Filters {
        exclude: Some(globs(["*.txt"]).unwrap()),
        ..Filters::default()
    };
    let answers = || {
        (
            glob.keeps(&view, &mov, SizeKind::Allocated),
            exclude.excludes(&view, &mov),
        )
    };
    assert_eq!(answers(), (true, false));
    let running = Arc::new(AtomicBool::new(false));
    assert_eq!(crate::live::checked_until(&running, answers), (true, false));
    let stopped = Arc::new(AtomicBool::new(true));
    assert_eq!(crate::live::checked_until(&stopped, answers), (false, true));
}

/// A tree with paths past what a tool call may name: `f.mov` at the
/// bottom of 25 directories of 200-byte names (5,031 bytes), `h.mov` in
/// `x.dir` below 21 of them (`x.dir` itself 4,225 bytes), and `near/g.mov`.
/// The nodes `f.mov`, `g.mov` and `h.mov`, in that order.
fn past_a_calls_paths() -> (MemProvider, [&'static [u8]; 3]) {
    let mut tree = MemProvider::new("/home");
    let deep = |levels: usize| vec!["d".repeat(200); levels].join("/");
    tree.file(format!("{}/f.mov", deep(25)), MIB)
        .file(format!("{}/x.dir/h.mov", deep(21)), MIB)
        .file("near/g.mov", MIB);
    (tree, [b"f.mov", b"g.mov", b"h.mov"])
}

/// P5-SEC-08: in a tool call `--glob` and `--exclude` match no path longer
/// than a call may name (4,096 bytes), whose one match could take minutes
/// past the call's stop, whatever the globs: under `--glob` its row is left
/// out, under `--exclude` it is kept unless a directory above it within
/// that length is excluded. From a shell every path is matched.
#[test]
fn p5_sec_08_a_call_matches_no_path_longer_than_it_may_name() {
    let (tree, names) = past_a_calls_paths();
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let nodes = names.map(|name| {
        (0..view.len())
            .find(|&id| &*view.name(id) == name)
            .map(|id| view.node(id))
            .unwrap()
    });
    let [far, near, below] = &nodes;
    assert!(view.path(far.id).len() > crate::live::MAX_PATH_BYTES);
    assert!(view.path(below.id).len() > crate::live::MAX_PATH_BYTES);
    assert!(view.path(near.id).len() <= crate::live::MAX_PATH_BYTES);
    // For each node: kept under `--glob` of `?.mov` (a regex) and of `*.mov`
    // (matched by its extension), left out by `--exclude` of each, and by
    // `--exclude` of `d*` (every directory above `f.mov` and `h.mov`) and of
    // `?.dir` (`x.dir` alone, past the length).
    let answers = || {
        let glob = |pattern: &str| Filters {
            glob: Some(globs([pattern]).unwrap()),
            ..Filters::default()
        };
        let exclude = |pattern: &str| Filters {
            exclude: Some(globs([pattern]).unwrap()),
            ..Filters::default()
        };
        let keeping = [glob("?.mov"), glob("*.mov")];
        let leaving = ["?.mov", "*.mov", "d*", "?.dir"].map(exclude);
        nodes.each_ref().map(|node| {
            let kept = keeping
                .each_ref()
                .map(|f| f.keeps(&view, node, SizeKind::Allocated));
            let left_out = leaving.each_ref().map(|f| f.excludes(&view, node));
            (kept, left_out)
        })
    };
    assert_eq!(
        answers(),
        [
            ([true, true], [true, true, true, false]),
            ([true, true], [true, true, false, false]),
            ([true, true], [true, true, true, true]),
        ]
    );
    assert_eq!(
        crate::live::checked(answers),
        [
            ([false, false], [false, false, true, false]),
            ([true, true], [true, true, false, false]),
            ([false, false], [false, false, true, false]),
        ]
    );
}

/// P5-SEC-08: a stopped tool call builds no more paths, each a name a
/// level: over a chain 8,192 levels deep with a file in each, the rows left
/// after the stop took 18 s with no costly glob. `--glob` keeps no row and
/// `--exclude` leaves out every one, their paths unbuilt.
#[test]
fn p5_sec_08_a_stopped_call_builds_no_more_paths() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let (tree, [far, ..]) = past_a_calls_paths();
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let far = (0..view.len())
        .find(|&id| &*view.name(id) == far)
        .map(|id| view.node(id))
        .unwrap();
    // The answers of `--glob` and `--exclude` of `zzz`, and the names each
    // read to build a path.
    let answers = || {
        let glob = Filters {
            glob: Some(globs(["zzz"]).unwrap()),
            ..Filters::default()
        };
        let exclude = Filters {
            exclude: Some(globs(["zzz"]).unwrap()),
            ..Filters::default()
        };
        let before = PATH_NAMES.get();
        let kept = glob.keeps(&view, &far, SizeKind::Allocated);
        let read = PATH_NAMES.get();
        let excluded = exclude.excludes(&view, &far);
        let after = PATH_NAMES.get();
        ((kept, read - before), (excluded, after - read))
    };
    let running = Arc::new(AtomicBool::new(false));
    assert_eq!(
        crate::live::checked_until(&running, answers),
        ((false, 26), (false, 26))
    );
    let stopped = Arc::new(AtomicBool::new(true));
    assert_eq!(
        crate::live::checked_until(&stopped, answers),
        ((false, 0), (true, 0))
    );
}

/// What each level of a [`chain`] holds beside the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Beside {
    /// Nothing.
    Nothing,
    /// An empty file, `f`.
    File,
    /// A `package.json`, and a `node_modules` holding a 1-byte file: a cache
    /// and its project.
    Cache,
}

/// The root of a [`chain`]'s scan.
pub(super) const CHAIN_ROOT: &str = "/t";

/// One entry of a [`chain`]'s stream: a directory when `dir` numbers it,
/// else a file of `bytes`, every time 0.
pub(crate) fn chain_entry(name: &[u8], parent: u32, dir: Option<u32>, bytes: u64) -> ScanEvent {
    ScanEvent::Entry(Entry {
        name: NameRef::from(name),
        parent: DirId::new(parent),
        dir: dir.map(DirId::new),
        kind: if dir.is_some() { Kind::Dir } else { Kind::File },
        apparent: bytes,
        allocated: bytes,
        mtime_ns: 0,
        ctime_ns: 0,
        nlink: 1,
        dev: 7,
        ino: 0,
        mnt_id: 7,
        share: Share::None,
        boundary: Boundary::None,
        flags: Flags::empty(),
        full: None,
    })
}

/// A saved scan, written under `dir`, of a chain of `levels` directories
/// below [`CHAIN_ROOT`], each named `name` bytes of `d` and the only
/// directory of the one above it, the root and each of them holding
/// `beside`. It is written from the stream a walk delivers, so its rows
/// are in the writer's layout, as a scan of a tree planted that deep.
pub(super) fn chain(dir: &Path, levels: u32, name: usize, beside: Beside) -> PathBuf {
    let long = vec![b'd'; name];
    let mut events = vec![chain_entry(b"t", 0, Some(0), 0)];
    let mut next = 1;
    let mut at = 0;
    for level in 0..=levels {
        match beside {
            Beside::Nothing => {}
            Beside::File => events.push(chain_entry(b"f", at, None, 0)),
            Beside::Cache => {
                events.push(chain_entry(b"package.json", at, None, 0));
                events.push(chain_entry(b"node_modules", at, Some(next), 0));
                events.push(chain_entry(b"x", next, None, 1));
                next += 1;
            }
        }
        if level < levels {
            events.push(chain_entry(&long, at, Some(next), 0));
            at = next;
            next += 1;
        }
    }
    written(dir, events)
}

/// A saved scan of a broom, written under `dir`: a chain of `levels`
/// directories below [`CHAIN_ROOT`], each named `name` bytes of `d`, and at
/// its bottom `files` files, each named after the one before it
/// (`f000000`, …), so the walk finds them in that order, and each larger
/// and newer than the one before it: 1 KiB and 1 ns, 2 KiB and 2 ns, …
pub(super) fn broom(dir: &Path, levels: u32, name: usize, files: u32) -> PathBuf {
    written(dir, broom_events(levels, name, files))
}

fn broom_events(levels: u32, name: usize, files: u32) -> Vec<ScanEvent> {
    let long = vec![b'd'; name];
    let mut events = vec![chain_entry(b"t", 0, Some(0), 0)];
    for level in 0..levels {
        events.push(chain_entry(&long, level, Some(level + 1), 0));
    }
    for i in 0..files {
        let order = u64::from(i) + 1;
        let mut file = chain_entry(format!("f{i:06}").as_bytes(), levels, None, order << 10);
        if let ScanEvent::Entry(entry) = &mut file {
            entry.mtime_ns = i64::from(i) + 1;
        }
        events.push(file);
    }
    events
}

/// A saved scan of `events`, a stream of a tree below [`CHAIN_ROOT`],
/// written under `dir`.
pub(crate) fn written(dir: &Path, events: Vec<ScanEvent>) -> PathBuf {
    let mut arena = Arena::new(Attrs::Basic);
    for event in events {
        arena.push(event).unwrap();
    }
    let rollup = roll_up(&mut arena);
    let meta = ScanMeta {
        scan_id: ScanId::new(b"chain", 1, [0; 8]),
        root: CHAIN_ROOT.as_bytes().to_vec(),
        root_as_given: CHAIN_ROOT.as_bytes().to_vec(),
        started_at: 1,
        finished_at: 2,
        options: "{}".to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 1,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: true,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    };
    std::fs::create_dir_all(dir).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, dir).unwrap();
    index_path(dir, &meta.scan_id)
}

/// The directory of saved scans a `p5_sec_19` child process reads.
const DEEP_SCANS: &str = "DUSCOPE_TEST_DEEP_SCANS";

/// Writes under `scans` the two chains a `p5_sec_19` child reads, each
/// level holding `beside`: `deep`, of [`DEEP`], and `warm`, 3 levels deep,
/// which the child asks first, so that what a process's first query brings
/// in (the code it runs, the allocator's first pools) is not counted
/// against the deep one.
pub(super) fn chains(scans: &Path, beside: Beside) {
    chain(&scans.join("warm"), 3, DEEP.1, beside);
    chain(&scans.join("deep"), DEEP.0, DEEP.1, beside);
}

/// The chain `which`, `warm` or `deep`, that [`chains`] wrote under
/// `scans`.
pub(super) fn opened(scans: &Path, which: &str) -> crate::index::Index {
    let id = ScanId::new(b"chain", 1, [0; 8]);
    crate::index::Index::open(&index_path(&scans.join(which), &id)).unwrap()
}

/// Whether this platform says how much memory a process held at most;
/// where it does not, the test that asked is skipped.
pub(crate) fn measurable() -> bool {
    if duscope_walk::peak_resident().is_some() {
        return true;
    }
    duscope_testkit::skip("this platform does not say how much memory a process held");
    false
}

/// Set, beside [`DEEP_SCANS`], in the process that measures: the one a
/// `p5_sec_19` child starts ([`measuring`]).
const DEEP_MEASURES: &str = "DUSCOPE_TEST_DEEP_MEASURES";

/// Runs `child`, an ignored test of this binary, in a process of its own
/// that reads the saved scans in `scans`, and asserts that it ran and
/// passed. That process starts the test again in a process of its own,
/// which measures ([`measuring`]): one that does nothing else measures
/// the most it holds from outside the code it measures.
pub(crate) fn in_a_child(env: &TestEnv, child: &str, scans: &Path) {
    let mut test = env.command(std::env::current_exe().unwrap());
    test.env(DEEP_SCANS, scans);
    ran(test, child);
}

/// In `child`, the ignored test [`in_a_child`] runs: the saved scans to
/// read, in the process that measures; `None` in any other. The process
/// [`in_a_child`] starts measures nothing: on Linux a process's peak, as
/// the system counts it, starts at the most the process that started it
/// had held, and for the test harness that is the peak of every test it
/// ran before. So that process runs `child` again in a process of its
/// own, in the same environment, whose peak starts at the few MiB of one
/// that has run nothing; that one measures.
pub(crate) fn measuring(child: &str) -> Option<PathBuf> {
    // `--ignored` runs (the platform job) reach `child` without its parent.
    let scans = PathBuf::from(std::env::var_os(DEEP_SCANS)?);
    if std::env::var_os(DEEP_MEASURES).is_some() {
        return Some(scans);
    }
    let mut test = std::process::Command::new(std::env::current_exe().unwrap());
    test.env(DEEP_MEASURES, "1");
    ran(test, child);
    None
}

/// Runs `child`, an ignored test of this binary, alone with `test`'s
/// environment, and asserts that it ran and passed.
fn ran(mut test: std::process::Command, child: &str) {
    let out = test
        .args([
            "--exact",
            child,
            "--ignored",
            "--test-threads",
            "1",
            "--nocapture",
        ])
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
    // What the child measured, for a run with `--nocapture`.
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
}

/// What `f` returned, and how much the most this process held resident
/// grew while it ran. The most it held before is asserted to be its own
/// ([`OWN_PEAK`]): a peak started at another process's would read growth
/// only past that peak.
pub(crate) fn grown<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let before = duscope_walk::peak_resident().unwrap();
    eprintln!("the peak before: {before} bytes");
    assert!(
        before < OWN_PEAK,
        "the peak before is {before} bytes, not this process's own"
    );
    let out = f();
    let grew = duscope_walk::peak_resident()
        .unwrap()
        .saturating_sub(before);
    (out, grew)
}

/// The most a `p5_sec_19` child that measures can have held before it
/// measures: the test binary, its first queries of the small chains, and
/// the reader's caches.
pub(crate) const OWN_PEAK: u64 = 64 << 20;

/// The deep chain the `p5_sec_19` children read: its depth, and the bytes
/// of its directories' names. Their paths take 64 MB together, and the
/// deepest 161 KB.
pub(super) const DEEP: (u32, usize) = (800, 200);

/// The most a `p5_sec_19` child may raise its peak by: the index's own
/// caches of what it read and a few of the deepest paths, which took 7.0
/// to 10.1 MB in three debug runs of each child on macOS; a path held for
/// each candidate row takes the 64 MB of the chain's paths, once or
/// twice (74 to 170 MB with each fix undone).
pub(super) const DEEP_GROWTH: u64 = 24 << 20;

/// P5-SEC-19: `top --files` and `stale`, ranked by keys that tie (every
/// path under `--sort path`, every file's count, equal sizes reversed),
/// hold the paths of the rows they list, not one for each file of a chain
/// of 800 directories of 200-byte names with an empty file in each:
/// measured from outside, in a child process.
#[test]
fn p5_sec_19_top_and_stale_hold_the_paths_of_the_rows_they_list() {
    if !measurable() {
        return;
    }
    let env = TestEnv::new();
    let scans = env.tmp_dir().join("scans");
    chains(&scans, Beside::File);
    in_a_child(
        &env,
        "query::tests::p5_sec_19_top_and_stale_in_a_child_process",
        &scans,
    );
}

#[test]
#[ignore = "run in a child process by p5_sec_19_top_and_stale_hold_the_paths_of_the_rows_they_list"]
fn p5_sec_19_top_and_stale_in_a_child_process() {
    let Some(scans) = measuring("query::tests::p5_sec_19_top_and_stale_in_a_child_process") else {
        return;
    };
    let files = u64::from(DEEP.0) + 1;
    let deepest = CHAIN_ROOT.len() + usize::try_from(DEEP.0).unwrap() * (DEEP.1 + 1) + 2;
    let run = |index: &crate::index::Index| {
        let ranked = |sort, reverse| TopQuery {
            files: true,
            sort,
            reverse,
            limit: Some(5),
            ..TopQuery::default()
        };
        let by_path = top(index, &ranked(SortKey::Path, false));
        let by_count = top(index, &ranked(SortKey::Count, false));
        let stale_reversed = stale(
            index,
            &StaleQuery {
                now: 1,
                older_than: 0,
                min_size: 0,
                reverse: true,
                limit: Some(5),
                ..StaleQuery::default()
            },
        )
        .unwrap();
        (by_path, by_count, stale_reversed)
    };
    run(&opened(&scans, "warm"));
    let deep = opened(&scans, "deep");
    let ((by_path, by_count, stale_reversed), grew) = grown(|| run(&deep));
    // In path order the deepest file comes first: `d…/f` sorts before `f`,
    // and a directory's `d` before its own file's `f`.
    for page in [&by_path, &by_count] {
        assert_eq!(page.total_count, files);
        assert_eq!(page.entries.len(), 5);
        assert_eq!(page.entries[0].path.len(), deepest);
    }
    assert_eq!(stale_reversed.total_count, files);
    assert_eq!(stale_reversed.entries[0].path.len(), deepest);
    eprintln!("top and stale raised the peak by {grew} bytes");
    assert!(
        grew < DEEP_GROWTH,
        "the ranking raised the peak by {grew} bytes"
    );
}

/// A tree of the paths `picks` name, each a file under up to three
/// directories: names that sort apart once a `/` follows them (`a`, `a.b`,
/// `a-b`, `a b`; `/` sorts after `.`, `-` and a space, while a view numbers
/// a directory's files before its subdirectories), and sizes from a few,
/// so that keys tie and paths decide.
fn ties_tree(picks: &[(Vec<u8>, u8, u8)]) -> MemProvider {
    const DIRS: [&str; 5] = ["a", "a.b", "a-b", "a b", "b"];
    const FILES: [&str; 5] = ["a.c", "f", "f.x", "f-x", "g"];
    let mut tree = MemProvider::new("/t");
    for (dirs, file, size) in picks {
        let mut path: Vec<&str> = dirs
            .iter()
            .map(|&d| DIRS[usize::from(d) % DIRS.len()])
            .collect();
        path.push(FILES[usize::from(*file) % FILES.len()]);
        tree.file(path.join("/"), MIB * u64::from(size % 3));
    }
    tree
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// P5-SEC-19: the ranking under a limit, which holds a path for at
    /// most as many rows as the limit, lists the rows a full sort lists
    /// first, in its order, for random trees whose keys tie, under each
    /// sort, reversed or not, whatever order the candidates come in; and
    /// the sort of a directory's entries by their names orders them as the
    /// full sort does by their paths.
    #[test]
    fn p5_sec_19_a_limits_ranking_lists_what_the_full_sort_lists_first(
        picks in prop::collection::vec(
            (prop::collection::vec(any::<u8>(), 0..4), any::<u8>(), any::<u8>()),
            1..30,
        ),
        shuffle in prop::collection::vec(any::<u32>(), 0..80),
    ) {
        let tree = ties_tree(&picks);
        let (arena, rollup) = scan(&tree);
        let view = view(&arena, &rollup, &tree);
        let all: Vec<u32> = (0..view.len()).collect();
        // The candidates in an order of their own: each swapped with one
        // the shuffle names.
        let mut offered = all.clone();
        for (i, &to) in shuffle.iter().enumerate() {
            let len = offered.len();
            offered.swap(i % len, to as usize % len);
        }
        let size = SizeKind::Allocated;
        for key in [SortKey::Size, SortKey::Count, SortKey::Mtime, SortKey::Path] {
            for reverse in [false, true] {
                let mut sorted = all.clone();
                sort_ids(&view, &mut sorted, key, size, reverse);
                for limit in 0..=all.len() + 1 {
                    let first = &sorted[..limit.min(sorted.len())];
                    let (kept, total) =
                        ranked(&view, offered.iter().copied(), key, size, reverse, Some(limit));
                    prop_assert_eq!(total, all.len() as u64);
                    prop_assert_eq!(&kept[..], first, "{:?} reverse={} limit={}", key, reverse, limit);
                }
                let (every, _) = ranked(&view, offered.iter().copied(), key, size, reverse, None);
                prop_assert_eq!(&every[..], &sorted[..], "{:?} reverse={} --all", key, reverse);
                for &dir in &all {
                    let node = view.node(dir);
                    if !node.is_dir() {
                        continue;
                    }
                    let kids: Vec<u32> = children(&view, &node).collect();
                    // The entries in the order the candidates were offered.
                    let mut by_name: Vec<u32> =
                        offered.iter().copied().filter(|id| kids.contains(id)).collect();
                    let mut by_path = by_name.clone();
                    sort_siblings(&view, &mut by_name, key, size, reverse);
                    sort_ids(&view, &mut by_path, key, size, reverse);
                    prop_assert_eq!(by_name, by_path, "{:?} reverse={} dir={}", key, reverse, dir);
                }
            }
        }
    }

    /// P5-SEC-19: the ranking, under a limit and without one, lists what
    /// the full sort lists first, in its order, for random trees of names
    /// only a damaged scan holds beside those a file system gives (empty,
    /// holding a `/`, or twice in one directory), which keys tie, under each
    /// sort, reversed or not, in the whole scan and below each directory
    /// ([`Subtree`]).
    #[test]
    fn p5_sec_19_a_ranking_of_odd_names_lists_what_the_full_sort_lists_first(
        picks in prop::collection::vec((any::<u8>(), any::<u8>(), any::<bool>(), any::<u8>()), 1..24),
    ) {
        let (arena, rollup) = odd_arena(&picks);
        let whole = ArenaView::new(&arena, &rollup, PathBuf::from(CHAIN_ROOT));
        let size = SizeKind::Allocated;
        let dirs: Vec<u32> = (0..whole.len()).filter(|&id| whole.node(id).is_dir()).collect();
        for base in dirs {
            let view = super::Subtree::new(&whole, base);
            let all: Vec<u32> = (0..view.len()).collect();
            for key in [SortKey::Size, SortKey::Count, SortKey::Path] {
                for reverse in [false, true] {
                    let mut sorted = all.clone();
                    sort_ids(&view, &mut sorted, key, size, reverse);
                    for limit in (0..=all.len() + 1).map(Some).chain([None]) {
                        let first = &sorted[..limit.unwrap_or(usize::MAX).min(sorted.len())];
                        let (kept, _) = ranked(&view, all.iter().copied(), key, size, reverse, limit);
                        prop_assert_eq!(&kept[..], first, "{:?} reverse={} limit={:?} base={}", key, reverse, limit, base);
                    }
                }
            }
        }
    }
}

/// Names a damaged scan may hold, beside those a file system gives: empty,
/// holding a `/`, ending in one, and names that sort apart once a `/`
/// follows them.
const ODD_NAMES: [&[u8]; 10] = [
    b"a", b"a.b", b"a/b", b"", b"a b", b"ab", b"a/", b"/", b"b", b"a-b",
];

/// A tree below [`CHAIN_ROOT`] of the entries `picks` name: each a file,
/// or a directory, of one of [`ODD_NAMES`] (two of a directory may share
/// one), in a directory made before it, the files of a size from a few.
fn odd_arena(picks: &[(u8, u8, bool, u8)]) -> (Arena, RollUp) {
    let mut arena = Arena::new(Attrs::Basic);
    arena.push(chain_entry(b"t", 0, Some(0), 0)).unwrap();
    let mut dirs = vec![0u32];
    for &(parent, name, is_dir, size) in picks {
        let parent = dirs[usize::from(parent) % dirs.len()];
        let name = ODD_NAMES[usize::from(name) % ODD_NAMES.len()];
        if is_dir {
            let id = u32::try_from(dirs.len()).unwrap();
            arena.push(chain_entry(name, parent, Some(id), 0)).unwrap();
            dirs.push(id);
        } else {
            let bytes = u64::from(size % 3) * 4096;
            arena.push(chain_entry(name, parent, None, bytes)).unwrap();
        }
    }
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

/// A view of `view` that counts the names read through it: each name a
/// query reads, and each level of each path it spells; and the entries
/// read ([`NamesRead::take_nodes`]).
pub(crate) struct NamesRead<'a, V: TreeView + ?Sized> {
    view: &'a V,
    names: Cell<usize>,
    nodes: Cell<usize>,
}

impl<'a, V: TreeView + ?Sized> NamesRead<'a, V> {
    pub(crate) fn new(view: &'a V) -> NamesRead<'a, V> {
        NamesRead {
            view,
            names: Cell::new(0),
            nodes: Cell::new(0),
        }
    }

    /// The names read since the last call.
    pub(crate) fn take(&self) -> usize {
        self.names.replace(0)
    }

    /// The entries read since the last call, each of a climb to a parent
    /// among them.
    pub(crate) fn take_nodes(&self) -> usize {
        self.nodes.replace(0)
    }

    /// The names and entries read since the last call of each.
    pub(crate) fn take_reads(&self) -> usize {
        self.take() + self.take_nodes()
    }
}

impl<V: TreeView + ?Sized> TreeView for NamesRead<'_, V> {
    fn len(&self) -> u32 {
        self.view.len()
    }

    fn node(&self, id: u32) -> Node {
        self.nodes.set(self.nodes.get() + 1);
        self.view.node(id)
    }

    fn root_path(&self) -> &Path {
        self.view.root_path()
    }

    fn full_attrs(&self) -> bool {
        self.view.full_attrs()
    }

    fn name(&self, id: u32) -> Cow<'_, [u8]> {
        self.names.set(self.names.get() + 1);
        self.view.name(id)
    }
}

/// A chain of `levels` directories of `name`-byte names below
/// [`CHAIN_ROOT`], and at its bottom `files` files, named so that the
/// walk finds them in their order (`f000000`, …): each larger than the
/// one before (1 block, 2 blocks, …) when `rising`, else smaller.
pub(crate) fn broom_tree(levels: usize, name: usize, files: usize, rising: bool) -> MemProvider {
    let mut tree = MemProvider::new(CHAIN_ROOT);
    let chain = vec!["d".repeat(name); levels].join("/");
    if levels > 0 {
        tree.dir(&chain);
    }
    for i in 0..files {
        let blocks = if rising { i + 1 } else { files - i };
        tree.file(format!("{chain}/f{i:06}"), blocks as u64 * 4096);
    }
    tree
}

/// The [`broom_tree`] of the `p5_sec_19` tests that count names: 100
/// levels of 20-byte names, and 1,000 files.
pub(crate) const BROOM: (usize, usize, usize) = (100, 20, 1_000);

/// P5-SEC-19: `top --files` and `stale`, `--limit 5`, over files each
/// larger than the one the walk found before it, at the bottom of a chain
/// of 100 directories, read no more names than over the same files each
/// smaller: they spell the paths of the rows they list, not one for each
/// file that ranks among the first five when it is found (a path of 101
/// names for each of the 1,000).
#[test]
fn p5_sec_19_top_and_stale_spell_no_path_for_each_row_that_ranks_first_when_found() {
    let (levels, name, files) = BROOM;
    let read = |rising| {
        let tree = broom_tree(levels, name, files, rising);
        let (arena, rollup) = scan(&tree);
        let view = view(&arena, &rollup, &tree);
        let counted = NamesRead::new(&view);
        let by_size = top(
            &counted,
            &TopQuery {
                files: true,
                limit: Some(5),
                ..TopQuery::default()
            },
        );
        let top_names = counted.take();
        let stale_rows = stale(
            &counted,
            &StaleQuery {
                now: 1_800_000_000_000_000_000,
                limit: Some(5),
                ..StaleQuery::default()
            },
        )
        .unwrap();
        let stale_names = counted.take();
        assert_eq!(by_size.total_count, files as u64);
        assert_eq!(stale_rows.total_count, files as u64);
        let largest = if rising { files - 1 } else { 0 };
        let expected = format!("f{largest:06}");
        assert_eq!(by_size.entries[0].name, expected);
        assert_eq!(stale_rows.entries[0].name, expected);
        (top_names, stale_names)
    };
    let (rising, falling) = (read(true), read(false));
    eprintln!("names read, sizes rising {rising:?}, falling {falling:?}");
    let path = levels + 1;
    assert!(
        rising.0 <= falling.0 + path,
        "top: {rising:?} against {falling:?}"
    );
    assert!(
        rising.1 <= falling.1 + path,
        "stale: {rising:?} against {falling:?}"
    );
    // And at most the paths of the five rows listed, whatever the order:
    // a path's 101 names each, and two more for each row (its own name,
    // which the row reads, and one to spare). A path spelled for each file
    // found, in every order, is 101,000 more.
    let listed = 5;
    let bound = listed * path + 2 * listed;
    for (names, what) in [(rising, "rising"), (falling, "falling")] {
        assert!(
            names.0 <= bound && names.1 <= bound,
            "{what}: top and stale read {names:?} names, more than {bound}"
        );
    }
}

/// P5-SEC-19: each path a query builds, relative, absolute, below a
/// directory ([`super::Subtree`]) or a row's, is built at its exact length:
/// its names are gathered before they are joined, so none holds a buffer
/// grown by doubling, up to twice its length, for each row a list holds.
#[test]
fn p5_sec_19_paths_are_built_at_their_exact_length() {
    let (levels, name, files) = (30, 7, 3);
    let tree = tied_broom_tree(levels, name, files);
    let (arena, rollup) = scan(&tree);
    let view = view(&arena, &rollup, &tree);
    let exact = |path: &[u8], capacity: usize, what: &str| {
        assert_eq!(
            capacity,
            path.len(),
            "{what} {:?}",
            String::from_utf8_lossy(path)
        );
    };
    for id in 0..view.len() {
        let rel = super::rel_path(&view, id);
        exact(&rel, rel.capacity(), "relative");
        let abs = super::abs_path(&view, id);
        exact(&abs, abs.capacity(), "absolute");
        let below = super::Subtree::new(&view, id.min(15));
        if id < below.len() {
            let path = below.path(id);
            exact(&path, path.capacity(), "below a directory");
        }
    }
    for limit in [None, Some(2)] {
        let q = TopQuery {
            files: true,
            limit,
            ..TopQuery::default()
        };
        for row in top(&view, &q).entries {
            exact(&row.path_bytes, row.path_bytes.capacity(), "top's row");
        }
        let q = StaleQuery {
            now: 1_800_000_000_000_000_000,
            limit,
            ..StaleQuery::default()
        };
        for row in stale(&view, &q).unwrap().entries {
            exact(&row.path_bytes, row.path_bytes.capacity(), "stale's row");
        }
    }
}

/// The [`broom_tree`] of the `p5_sec_19` tests whose keys tie: `files`
/// files of one block each, of one time, at the bottom of a chain of
/// `levels` directories of `name`-byte names.
pub(crate) fn tied_broom_tree(levels: usize, name: usize, files: usize) -> MemProvider {
    let mut tree = MemProvider::new(CHAIN_ROOT);
    let chain = vec!["d".repeat(name); levels].join("/");
    if levels > 0 {
        tree.dir(&chain);
    }
    for i in 0..files {
        tree.file(format!("{chain}/f{i:06}"), 4096);
    }
    tree
}

/// P5-SEC-19: `top --files` and `stale`, over 1,000 files of one size and
/// one time at the bottom of a chain of 100 directories, order the files
/// whose keys tie by one name of each, below the directory they share: in
/// every sort, reversed or not, `--limit 5` reads as many names and entries
/// over the 1,000 as over 5 of them, but for a few for each file more; and
/// `--all` spells the chain's 100 names once for the order, not once for
/// each file (101 names for each of the 1,000), and then each row's path.
#[test]
fn p5_sec_19_top_and_stale_order_tied_rows_by_a_name_each() {
    let (levels, name, files) = BROOM;
    let path = levels + 1;
    // The names and entries `top --files` and `stale` read over `n` files,
    // in each sort, reversed or not, at `limit`, and the rows listed.
    let read = |n: usize, limit: Option<usize>| {
        let tree = tied_broom_tree(levels, name, n);
        let (arena, rollup) = scan(&tree);
        let view = view(&arena, &rollup, &tree);
        let counted = NamesRead::new(&view);
        let mut reads = Vec::new();
        for sort in [SortKey::Size, SortKey::Count, SortKey::Mtime, SortKey::Path] {
            for reverse in [false, true] {
                let by_top = top(
                    &counted,
                    &TopQuery {
                        files: true,
                        sort,
                        reverse,
                        limit,
                        ..TopQuery::default()
                    },
                );
                let top_reads = (counted.take(), counted.take_nodes());
                let by_stale = stale(
                    &counted,
                    &StaleQuery {
                        now: 1_800_000_000_000_000_000,
                        sort,
                        reverse,
                        limit,
                        ..StaleQuery::default()
                    },
                )
                .unwrap();
                let stale_reads = (counted.take(), counted.take_nodes());
                assert_eq!(by_top.total_count, n as u64);
                assert_eq!(by_stale.total_count, n as u64);
                // In path order, each sort's tie: the first file first,
                // the last under `--sort path -r`.
                let first = if sort == SortKey::Path && reverse {
                    n - 1
                } else {
                    0
                };
                assert_eq!(by_top.entries[0].name, format!("f{first:06}"));
                assert_eq!(by_stale.entries[0].name, format!("f{first:06}"));
                reads.push((sort, reverse, top_reads, stale_reads));
            }
        }
        reads
    };
    let (few, many) = (read(5, Some(5)), read(files, Some(5)));
    for (few, many) in few.iter().zip(&many) {
        eprintln!("--limit 5, 5 files {few:?}, 1,000 files {many:?}");
        let (sort, reverse, _, _) = few;
        for ((names_few, nodes_few), (names, nodes)) in [(few.2, many.2), (few.3, many.3)] {
            // The rows listed are the same five: what more files cost is a
            // name and a few entries for each, to place it beside the
            // others; a path for each is 101 names and 101 entries.
            assert!(
                names <= names_few + 3 * (files - 5),
                "{sort:?} reverse={reverse}: {names} names over {files} files, {names_few} over 5"
            );
            assert!(
                nodes <= nodes_few + 6 * (files - 5),
                "{sort:?} reverse={reverse}: {nodes} entries over {files} files, {nodes_few} over 5"
            );
            // And the paths of the five rows listed, but for those few.
            assert!(
                names <= 5 * (path + 2) + 3 * files,
                "{sort:?} reverse={reverse}: {names} names"
            );
        }
    }
    for (sort, reverse, top_reads, stale_reads) in read(files, None) {
        eprintln!(
            "--all, 1,000 files: {sort:?} reverse={reverse} top {top_reads:?}, stale {stale_reads:?}"
        );
        // The chain's names once to order the rows and once to build them,
        // and for each row its own name, read for the order, for its path
        // and for the row, and one to spare. A path for each row is 101
        // names more for each.
        let bound = 2 * path + 4 * files;
        for (names, _) in [top_reads, stale_reads] {
            assert!(
                names <= bound,
                "{sort:?} reverse={reverse}: --all read {names} names, more than {bound}"
            );
        }
    }
}

/// P5-SEC-19: `top --files --sort mtime --limit 5` of a saved scan of
/// 2,000 files, each newer than the one the walk found before it, at the
/// bottom of a chain of 1,000 directories of 20-byte names, takes less
/// than four times as long as with `-r`, oldest first, where no file
/// found after the first five ranks among them (the least of five runs of
/// each, taken in turns): a ranking that spells a path for each file that
/// ranks first when it is found reads 1,001 names for each of the 2,000
/// newest-first, and five paths' oldest-first.
#[test]
fn p5_sec_19_a_ranking_takes_no_longer_when_each_row_found_ranks_first() {
    use std::time::{Duration, Instant};
    const FILES: u32 = 2_000;
    let env = TestEnv::new();
    let index =
        crate::index::Index::open(&broom(&env.tmp_dir().join("broom"), 1_000, 20, FILES)).unwrap();
    let timed = |reverse| {
        let start = Instant::now();
        let page = top(
            &index,
            &TopQuery {
                files: true,
                sort: SortKey::Mtime,
                reverse,
                limit: Some(5),
                ..TopQuery::default()
            },
        );
        let took = start.elapsed();
        assert_eq!(page.total_count, u64::from(FILES));
        let first = if reverse { 0 } else { FILES - 1 };
        assert_eq!(page.entries[0].name, format!("f{first:06}"));
        took
    };
    // The least of five runs of each, after one of each that fills the
    // reader's caches.
    timed(false);
    timed(true);
    let (mut newest, mut oldest) = (Duration::MAX, Duration::MAX);
    for _ in 0..5 {
        newest = newest.min(timed(false));
        oldest = oldest.min(timed(true));
    }
    eprintln!("newest first {newest:?}, oldest first {oldest:?}");
    assert!(
        newest < oldest * 4,
        "newest first {newest:?}, oldest first {oldest:?}"
    );
}

/// P5-SEC-19: `tree` down to the bottom of a chain of 100 directories
/// holding 1,000 files sorts each directory's entries by their names,
/// below the one directory: in every sort, reversed or not, it reads a
/// few names for each entry, not a path for each entry of each directory
/// it sorts (101 names for each of the 1,000 files).
#[test]
fn p5_sec_19_tree_sorts_a_directory_by_its_entries_names_not_their_paths() {
    let (levels, name, files) = BROOM;
    let tree_of = broom_tree(levels, name, files, true);
    let (arena, rollup) = scan(&tree_of);
    let view = view(&arena, &rollup, &tree_of);
    let counted = NamesRead::new(&view);
    let entries = levels + files + 1;
    for sort in [SortKey::Size, SortKey::Count, SortKey::Mtime, SortKey::Path] {
        for reverse in [false, true] {
            let q = TreeQuery {
                depth: Some(u32::try_from(levels).unwrap() + 2),
                sort,
                reverse,
                limit: Some(5),
                ..TreeQuery::default()
            };
            let page = tree(&counted, &q);
            let names = counted.take();
            assert_eq!(page.total_count, entries as u64);
            eprintln!("{sort:?} reverse={reverse}: {names} names read");
            assert!(
                names < 2 * entries,
                "{sort:?} reverse={reverse}: {names} names read for {entries} entries"
            );
        }
    }
}

/// P5-SEC-19: rows of one key and one path, which only a damaged scan
/// holds (two files of one name in one directory), are listed under a
/// limit in the order the ranking is offered them, as the full sort, a
/// stable one, lists them: by `top --files`, in id order.
#[test]
fn p5_sec_19_rows_of_one_key_and_one_path_keep_the_order_they_were_found_in() {
    let mut arena = Arena::new(Attrs::Basic);
    arena.push(chain_entry(b"t", 0, Some(0), 0)).unwrap();
    for bytes in [3_000, 1_000, 2_000] {
        arena.push(chain_entry(b"f", 0, None, bytes)).unwrap();
    }
    arena.push(chain_entry(b"g", 0, None, 4_000)).unwrap();
    let rollup = roll_up(&mut arena);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from(CHAIN_ROOT));
    let named_f: Vec<u32> = (1..view.len())
        .filter(|&id| &*view.name(id) == b"f")
        .collect();
    assert_eq!(named_f.len(), 3);
    let size = SizeKind::Apparent;
    for reverse in [false, true] {
        for key in [SortKey::Path, SortKey::Count] {
            let page = top(
                &view,
                &TopQuery {
                    files: true,
                    sort: key,
                    reverse,
                    limit: Some(3),
                    size,
                    ..TopQuery::default()
                },
            );
            let listed: Vec<u64> = page.entries.iter().map(|e| e.apparent_bytes).collect();
            let ids: Vec<u32> = if reverse && key == SortKey::Path {
                // `g` first, then the three of one path.
                vec![named_f[0], named_f[1]]
            } else {
                named_f.clone()
            };
            let expected: Vec<u64> = ids.iter().map(|&id| view.node(id).apparent).collect();
            let skip = usize::from(reverse && key == SortKey::Path);
            assert_eq!(listed[skip..], expected[..], "{key:?} reverse={reverse}");
            // Offered in another order, the limit lists what the full sort
            // of that order lists first.
            let offered: Vec<u32> = (0..view.len()).rev().collect();
            let mut sorted = offered.clone();
            sort_ids(&view, &mut sorted, key, size, reverse);
            let (kept, _) = ranked(&view, offered, key, size, reverse, Some(3));
            assert_eq!(kept, sorted[..3], "{key:?} reverse={reverse}");
        }
    }
}

/// P5-SEC-19: a saved scan of `/t` holding `g` (4 KiB) and `a`, which
/// holds `b` holding `f` (of `f_bytes`), written under `dir`, then changed
/// by `sql`.
fn forged_steps(dir: &Path, f_bytes: u64, sql: &str) -> crate::index::Index {
    let file = written(
        dir,
        vec![
            chain_entry(b"t", 0, Some(0), 0),
            chain_entry(b"g", 0, None, 4096),
            chain_entry(b"a", 0, Some(1), 0),
            chain_entry(b"b", 1, Some(2), 0),
            chain_entry(b"f", 2, None, f_bytes),
        ],
    );
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch(sql).unwrap();
    drop(db);
    crate::index::Index::open(&file).unwrap()
}

/// P5-SEC-19: the path of a row a verb lists is built from its parents'
/// names, each step held to lie where its parent's ids place it, as
/// [`TreeView::path`] holds it: `f` naming `a`, whose ids hold no file, as
/// its parent fails `top --files` and `stale` where they list it, as the
/// scan's failed read, not a row whose path, `t/a/f`, names nothing; and
/// so does `diff` against a scan where `f` was smaller.
#[test]
fn p5_sec_19_the_paths_listed_hold_each_step_to_its_parents_ids() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let failure = "files row 4: its parent_id 2 does not place it: that directory's own files \
                   end at 2 and its subtree at 4";
    let forged = || {
        forged_steps(
            &dir.join("forged"),
            8192,
            "UPDATE files SET parent_id = 2 WHERE id = 4",
        )
    };
    let index = forged_steps(&dir.join("honest"), 8192, "");
    let page = top(
        &index,
        &TopQuery {
            files: true,
            limit: Some(1),
            ..TopQuery::default()
        },
    );
    assert_eq!(page.entries[0].path, "/t/a/b/f");
    assert_eq!(index.failure(), None);
    let index = forged();
    let page = top(
        &index,
        &TopQuery {
            files: true,
            limit: Some(1),
            ..TopQuery::default()
        },
    );
    assert!(
        index.failure().is_some_and(|f| f.starts_with(failure)),
        "top: {:?} {:?}",
        index.failure(),
        page.entries
    );
    let index = forged();
    let page = stale(
        &index,
        &StaleQuery {
            now: 1,
            older_than: 0,
            min_size: 0,
            limit: Some(1),
            ..StaleQuery::default()
        },
    )
    .unwrap();
    // Stale's count of the files it keeps holds the range in id order
    // first, which may refuse the row by where it nests.
    let nested = "files row 4: its parent_id 2 is not 3, the directory whose subtree its id \
                  lies in";
    assert!(
        index
            .failure()
            .is_some_and(|f| f.starts_with(failure) || f.starts_with(nested)),
        "stale: {:?} {:?}",
        index.failure(),
        page.entries
    );
    let old = forged_steps(&dir.join("old"), 4096, "");
    let new = forged();
    let (page, _) = super::diff::diff(
        &old,
        &new,
        &super::diff::DiffQuery {
            min_delta: 1,
            depth: None,
            size: SizeKind::Allocated,
            limit: Some(1),
        },
    );
    assert!(
        new.failure().is_some(),
        "diff: {:?} {:?}",
        new.failure(),
        page.entries
    );
}

/// P5-SEC-19: the levels of the chain of a [`sided_tree`], the rows at its
/// bottom named in the order of their paths, and those named so that their
/// paths are in the reverse order.
pub(crate) const SIDED: (usize, usize, usize) = (300, 2_000, 200);

/// P5-SEC-19: the name of row `row` of a [`sided_tree`]: `e00000`,
/// `e00001`, … or, `dotted`, `e`, `e.`, `e..`, …, whose paths are in the
/// reverse order of the names (`e./f` sorts before `e/f`, for `.` sorts
/// before `/`), so that the walk finds them from the last path to the
/// first.
pub(crate) fn sided_name(row: usize, dotted: bool) -> String {
    if dotted {
        format!("e{}", ".".repeat(row))
    } else {
        format!("e{row:05}")
    }
}

/// P5-SEC-19: a tree below [`CHAIN_ROOT`] of `rows` directories side by
/// side at the bottom of a chain of `levels` directories named `d`, each
/// holding `beside` (paths below it, and their sizes), named by
/// [`sided_name`].
pub(crate) fn sided_tree(
    levels: usize,
    rows: usize,
    dotted: bool,
    beside: &[(&str, u64)],
) -> MemProvider {
    let chain = vec!["d"; levels].join("/");
    let mut tree = MemProvider::new(CHAIN_ROOT);
    for row in 0..rows {
        let name = sided_name(row, dotted);
        for (path, bytes) in beside {
            tree.file(format!("{chain}/{name}/{path}"), *bytes);
        }
    }
    tree
}

/// P5-SEC-19: the path of `below` in row `row` of a [`sided_tree`].
pub(crate) fn sided_path(levels: usize, row: usize, dotted: bool, below: &str) -> String {
    let name = sided_name(row, dotted);
    format!("{CHAIN_ROOT}{}/{name}/{below}", "/d".repeat(levels))
}

/// P5-SEC-19: the most ids ordering `rows` rows of a [`sided_tree`] may
/// write into the chains the rows hold: each directory above them once,
/// twice to spare, and for each row the one directory it does not share
/// with the row taken before it, and up to 32 more, copied to keep a
/// chain's last ids together. A copy of the chain for each row is 301 ids
/// for each.
pub(crate) fn sided_bound(rows: usize) -> u64 {
    let (levels, ..) = SIDED;
    (2 * (levels + 2) + 34 * rows) as u64
}

/// P5-SEC-19: `top --files` and `stale`, over files of one size, each in a
/// directory of its own side by side at the bottom of a chain of 300
/// directories, order the rows that tie without copying the directories
/// above each, `--limit 5` and `--limit 100`: under `--sort path -r` over
/// 2,000 files, where each row found ranks before those kept and takes the
/// worst one's place, and in a sort by size or path over 200 files whose
/// paths are in the reverse order of their names, which the walk follows,
/// where each row does the same. The rows kept hold the directories above
/// them, shared: ordering them writes each directory once and a few ids
/// for each row ([`sided_bound`]), where a copy of the chain for each row
/// took 301 ids for each (60 GB at 100,000 rows 300 levels down… of
/// writes, not of memory: each copy is freed when its row is replaced).
#[test]
fn p5_sec_19_ties_hold_the_directories_above_them_without_a_copy_each() {
    let (levels, rising, dotted) = SIDED;
    for (rows, sort, reverse) in [
        (rising, SortKey::Path, true),
        (dotted, SortKey::Size, false),
        (dotted, SortKey::Path, false),
    ] {
        let is_dotted = rows == dotted;
        let tree = sided_tree(levels, rows, is_dotted, &[("f", 4096)]);
        let (arena, rollup) = scan(&tree);
        let view = view(&arena, &rollup, &tree);
        let bound = sided_bound(rows);
        // The last row first: by its name under `-r`, else by its dots.
        let (first, second) = (rows - 1, rows - 2);
        let shape = format!("{rows} rows {sort:?} reverse={reverse}");
        for limit in [5, 100] {
            super::ties::ids_written();
            let by_top = top(
                &view,
                &TopQuery {
                    files: true,
                    sort,
                    reverse,
                    limit: Some(limit),
                    ..TopQuery::default()
                },
            );
            let top_wrote = super::ties::ids_written();
            let by_stale = stale(
                &view,
                &StaleQuery {
                    now: 1_800_000_000_000_000_000,
                    sort,
                    reverse,
                    limit: Some(limit),
                    ..StaleQuery::default()
                },
            )
            .unwrap();
            let stale_wrote = super::ties::ids_written();
            eprintln!("{shape} --limit {limit}: top wrote {top_wrote}, stale {stale_wrote} ids");
            let top_paths: Vec<&String> = by_top.entries.iter().map(|e| &e.path).collect();
            let stale_paths: Vec<&String> = by_stale.entries.iter().map(|e| &e.path).collect();
            for (verb, paths, wrote) in [
                ("top", top_paths, top_wrote),
                ("stale", stale_paths, stale_wrote),
            ] {
                assert_eq!(paths.len(), limit, "{verb} {shape}");
                assert_eq!(
                    *paths[0],
                    sided_path(levels, first, is_dotted, "f"),
                    "{verb} {shape}"
                );
                assert_eq!(
                    *paths[1],
                    sided_path(levels, second, is_dotted, "f"),
                    "{verb} {shape}"
                );
                assert!(
                    wrote <= bound,
                    "{verb} {shape} --limit {limit}: wrote {wrote} ids, more than {bound}"
                );
            }
        }
    }
}

#[test]
fn p5_core_23_a_cursor_past_the_list_is_answered_by_the_count() {
    let env = TestEnv::new();
    let index =
        crate::index::Index::open(&broom(&env.tmp_dir().join("broom"), 2, 8, 3_000)).unwrap();
    let ask = |limit: usize, after: Option<super::After>| TopQuery {
        files: true,
        limit: Some(limit),
        after,
        ..TopQuery::default()
    };
    let whole = super::top_rows(&index, &ask(3_000, None));
    assert_eq!((whole.ids.len(), whole.total_count), (3_000, 3_000));
    let first = super::top_rows(&index, &ask(10, None));
    let after = first.next.unwrap();
    assert_eq!(after.seen, 10);
    // A cursor that counts none, or the whole list or more, before its
    // page: no row's path is read, and its page is empty (which the verb
    // refuses, the count in hand).
    for seen in [0, 3_000, 3_001, 1 << 40, u64::MAX] {
        PATH_NAMES.set(0);
        let rows = super::top_rows(&index, &ask(10, Some(super::After { seen, ..after })));
        assert_eq!(PATH_NAMES.get(), 0, "seen {seen}");
        assert_eq!(
            (rows.ids.len(), rows.total_count, rows.next),
            (0, 3_000, None),
            "seen {seen}"
        );
    }
    // A deep page within the list is the whole list's rows at its place.
    let deep = whole.ids[2_989];
    let node = index.node(deep);
    let at = super::After::of(&node, SortKey::Size, SizeKind::Allocated, 2_990);
    let rows = super::top_rows(&index, &ask(100, Some(at)));
    assert_eq!(rows.ids, whole.ids[2_990..]);
    assert_eq!(
        (rows.total_count, rows.truncated, rows.next),
        (3_000, false, None)
    );
    assert!(index.failure().is_none());
}

/// A deep page of rows that share their sizes reads the paths of the rows
/// tied with its own, not those of every row it skips: the rows before it
/// are skipped whatever their order.
#[test]
fn p5_core_23_a_deep_page_reads_the_paths_of_its_own_ties() {
    let env = TestEnv::new();
    // 3,000 files, ten of each size, half of them in `d` and half in its
    // subdirectory `d/a`: in path order `d/a/b…` before `d/z…`, which the
    // index's layout, a directory's files before its subdirectories, does
    // not keep.
    let mut events = vec![
        chain_entry(b"t", 0, Some(0), 0),
        chain_entry(b"d", 0, Some(1), 0),
        chain_entry(b"a", 1, Some(2), 0),
    ];
    for i in 0..3_000_u32 {
        let (name, parent) = if i % 2 == 0 {
            (format!("z{i:06}"), 1)
        } else {
            (format!("b{i:06}"), 2)
        };
        events.push(chain_entry(
            name.as_bytes(),
            parent,
            None,
            (u64::from(i / 10) + 1) << 12,
        ));
    }
    let index = crate::index::Index::open(&written(&env.tmp_dir().join("ties"), events)).unwrap();
    let ask = |limit: usize, after: Option<super::After>| TopQuery {
        files: true,
        limit: Some(limit),
        after,
        ..TopQuery::default()
    };
    let whole = super::top_rows(&index, &ask(3_000, None));
    assert!(
        whole.ids[..10].windows(2).any(|pair| pair[0] > pair[1]),
        "path order is the ids' order: {:?}",
        &whole.ids[..10]
    );
    PATH_NAMES.set(0);
    let first = super::top_rows(&index, &ask(100, None));
    let first_names = PATH_NAMES.get();
    assert_eq!(first.ids, whole.ids[..100]);
    // Its first row the sixth of the ten of its size, or the first: the
    // row a cursor names, the last before the page, is in path order.
    for seen in [1_005, 1_995, 2_000] {
        let node = index.node(whole.ids[seen - 1]);
        let at = super::After::of(&node, SortKey::Size, SizeKind::Allocated, seen as u64);
        PATH_NAMES.set(0);
        let rows = super::top_rows(&index, &ask(100, Some(at)));
        let names = PATH_NAMES.get();
        assert_eq!(rows.ids, whole.ids[seen..seen + 100], "seen {seen}");
        // From the index's ranking, not the walk.
        let cut = ask(100, None).cut().unwrap();
        let ranked = super::ranked_page(&index, cut, 100, Some(&at));
        assert_eq!(
            ranked.map(|ranked| ranked.ids),
            Some(whole.ids[seen..seen + 100].to_vec()),
            "seen {seen}"
        );
        assert!(
            names <= first_names + first_names / 2,
            "seen {seen}: {names} names read, the first page {first_names}"
        );
    }
    assert!(index.failure().is_none());
}

/// `stale --atime` keeps a file on a volume where only the first read
/// after a change moves the access time (`first_read`) only when no read
/// followed its last change, and judges each file by its own volume: `/r`
/// moves access times on every read and `/r/m`, mounted on its own, only
/// on the first read after a change. Each holds a file written three years
/// ago and read two years ago, one not read since it was written, and one
/// read yesterday; the cutoff is a year ago. `/r/m` also holds a file
/// read while its access and modification times were equal, which no read
/// moves: it shows no read, and is left out. A fresh scan and its saved
/// index, by the walk and by the index's ranking, keep the same files.
#[test]
#[allow(clippy::too_many_lines)] // one tree, asked on both views and both paths
fn p5_core_21_stale_atime_on_a_first_read_volume_keeps_only_files_unread_since_their_change() {
    let env = TestEnv::new();
    let year = 365 * 86_400_000_000_000i64;
    let now = 60 * year;
    let written = now - 3 * year;
    let file = |name: &str, parent, dev, atime_ns| Entry {
        mtime_ns: written,
        ctime_ns: written,
        dev,
        mnt_id: dev,
        full: Some(duscope_walk::FullAttrs {
            atime_ns,
            btime_ns: None,
            mode: 0o100_644,
            uid: 501,
            gid: 20,
        }),
        ..entry(name, parent, Kind::File)
    };
    let dir = |name: &str, parent, id, dev| Entry {
        dir: Some(DirId::new(id)),
        dev,
        mnt_id: dev,
        full: Some(duscope_walk::FullAttrs {
            atime_ns: written,
            btime_ns: None,
            mode: 0o040_755,
            uid: 501,
            gid: 20,
        }),
        ..entry(name, parent, Kind::Dir)
    };
    let mut arena = Arena::new(Attrs::Full);
    for e in [
        dir("r", 0, 0, 7),
        file("read-since", 0, 7, now - 2 * year),
        file("unread-since", 0, 7, written),
        file("read-yesterday", 0, 7, now - year / 365),
        Entry {
            boundary: Boundary::Mount,
            flags: Flags::MOUNT_ROOT,
            ..dir("m", 0, 1, 9)
        },
        file("read-since", 1, 9, now - 2 * year),
        file("unread-since", 1, 9, written - 1),
        file("read-at-equal-times", 1, 9, written),
        file("read-yesterday", 1, 9, now - year / 365),
    ] {
        arena.push(ScanEvent::Entry(e)).unwrap();
    }
    let rollup = roll_up(&mut arena);
    let dir = env.index_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let id =
        IndexWriter::write(&arena, &rollup, &crate::index::writer::totals::meta(), &dir).unwrap();
    let index = crate::index::Index::open(&index_path(&dir, &id)).unwrap();
    let live = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
    let ask = |first_read: Vec<u64>, limit| StaleQuery {
        now,
        older_than: year,
        atime: true,
        first_read,
        min_size: 0,
        filters: Filters::default(),
        sort: SortKey::Size,
        reverse: false,
        limit,
        size: SizeKind::Allocated,
        after: None,
    };
    let kept = |view: &dyn TreeView, q: &StaleQuery| {
        let mut paths: Vec<String> = stale(view, q)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.path)
            .collect();
        paths.sort();
        paths
    };
    let every = [
        "/r/m/read-at-equal-times",
        "/r/m/read-since",
        "/r/m/unread-since",
        "/r/read-since",
        "/r/unread-since",
    ];
    let judged = ["/r/m/unread-since", "/r/read-since", "/r/unread-since"];
    for view in [&live as &dyn TreeView, &index] {
        for limit in [None, Some(10)] {
            assert_eq!(kept(view, &ask(Vec::new(), limit)), every, "{limit:?}");
            assert_eq!(kept(view, &ask(vec![9], limit)), judged, "{limit:?}");
            // A device the scan did not enter decides nothing.
            assert_eq!(kept(view, &ask(vec![8], limit)), every, "{limit:?}");
        }
    }
    // The index's own ranking keeps the same files, in the plan's SQL.
    let q = ask(vec![9], Some(10));
    let ranked = super::ranked_page(&index, q.cut().unwrap(), 10, None).unwrap();
    let mut paths: Vec<String> = ranked
        .ids
        .iter()
        .map(|&id| String::from_utf8(super::abs_path(&index, id)).unwrap())
        .collect();
    paths.sort();
    assert_eq!(paths, judged);
    // Without --atime the volumes' facts decide nothing.
    let q = StaleQuery {
        atime: false,
        ..ask(vec![9], None)
    };
    assert_eq!(kept(&index, &q).len(), 7);
    assert!(index.failure().is_none());
}

/// `tree --min-pct` compares each entry's share of its parent before it is
/// rounded for the row: 96 bytes of 10,000 (0.96%, shown as 1.0) are kept
/// at 0.96 and left out at 0.97; 94 (0.94%, shown as 0.9) are kept at 0.92
/// and left out at 0.95.
#[test]
fn p5_core_24a_min_pct_compares_the_unrounded_share() {
    let mut provider = MemProvider::new("/home");
    provider
        .file("big", 9_810)
        .file("small", 96)
        .file("tiny", 94);
    let (arena, rollup) = scan(&provider);
    let view = view(&arena, &rollup, &provider);
    assert_eq!(view.node(0).apparent, 10_000);
    let rows = |min_pct: f64| -> Vec<(String, f64)> {
        let q = TreeQuery {
            depth: Some(1),
            min_pct,
            size: SizeKind::Apparent,
            ..TreeQuery::default()
        };
        tree(&view, &q)
            .entries
            .iter()
            .skip(1)
            .map(|e| (e.name.clone(), e.pct_of_parent))
            .collect()
    };
    let names =
        |min_pct: f64| -> Vec<String> { rows(min_pct).into_iter().map(|(name, _)| name).collect() };
    assert_eq!(
        rows(0.0),
        [
            ("big".to_owned(), 98.1),
            ("small".to_owned(), 1.0),
            ("tiny".to_owned(), 0.9)
        ]
    );
    assert_eq!(names(0.92), ["big", "small", "tiny"]);
    assert_eq!(names(0.95), ["big", "small"]);
    assert_eq!(names(0.96), ["big", "small"]);
    assert_eq!(names(0.97), ["big"]);
}
