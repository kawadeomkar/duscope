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
    TreeView, by_type, globs, ranked, sort_ids, stale, top, tree,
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
fn chain_entry(name: &[u8], parent: u32, dir: Option<u32>, bytes: u64) -> ScanEvent {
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
pub(super) const DEEP_SCANS: &str = "DUSCOPE_TEST_DEEP_SCANS";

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
pub(super) fn measurable() -> bool {
    if duscope_walk::peak_resident().is_some() {
        return true;
    }
    duscope_testkit::skip("this platform does not say how much memory a process held");
    false
}

/// Runs `child`, an ignored test of this binary, alone in a process of its
/// own that reads the saved scans in `scans`, and asserts that it ran and
/// passed. A process that does nothing else measures the most it holds
/// from outside the code it measures.
pub(super) fn in_a_child(env: &TestEnv, child: &str, scans: &Path) {
    let out = env
        .command(std::env::current_exe().unwrap())
        .args([
            "--exact",
            child,
            "--ignored",
            "--test-threads",
            "1",
            "--nocapture",
        ])
        .env(DEEP_SCANS, scans)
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
/// grew while it ran.
pub(super) fn grown<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let before = duscope_walk::peak_resident().unwrap();
    let out = f();
    let grew = duscope_walk::peak_resident()
        .unwrap()
        .saturating_sub(before);
    (out, grew)
}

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
    // `--ignored` runs (the platform job) reach it without its parent.
    let Some(scans) = std::env::var_os(DEEP_SCANS).map(PathBuf::from) else {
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
    /// sort, reversed or not, whatever order the candidates come in.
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
            }
        }
    }
}
