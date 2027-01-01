//! P2-IDX-03: the reader, against the arena each index was written from,
//! and `--scan`'s resolution.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::{
    Attrs, Boundary, DirId, Entry, Flags, Kind, MemProvider, NameRef, ScanEvent, Share,
    WalkOptions, walk, walk_with,
};
use rusqlite::Connection;

use super::Index;
use crate::CoreError;
use crate::arena::Arena;
use crate::index::{IndexWriter, ScanId, ScanMeta, index_path};
use crate::query::{
    self, ArenaView, ByTypeQuery, Node, ScanQuery, ScanSelector, StaleQuery, Subtree, TopQuery,
    TreeQuery, TreeView, resolve_scan,
};
use crate::rollup::{RollUp, roll_up};
use crate::rules::Classes;

const DAY: i64 = 86_400 * 1_000_000_000;

fn meta(id: ScanId, root: &Path, started_at: i64) -> ScanMeta {
    ScanMeta {
        scan_id: id,
        root: root.as_os_str().as_encoded_bytes().to_vec(),
        root_as_given: root.as_os_str().as_encoded_bytes().to_vec(),
        started_at,
        finished_at: started_at + 1_000,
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

/// The reference fixture tree, scanned with `attrs`, and its index under
/// `dir`.
fn fixture_index(dir: &Path, attrs: Attrs) -> (Arena, RollUp, PathBuf, Index) {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().root()).unwrap();
    let opts = WalkOptions {
        attrs,
        ..WalkOptions::default()
    };
    let mut arena = Arena::new(attrs);
    walk(&root, &opts, |event| arena.push(event).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let id = ScanId::new(b"fixture", 1, [0; 8]);
    IndexWriter::write(&arena, &rollup, &meta(id.clone(), &root, 1), dir).unwrap();
    let index = Index::open(&index_path(dir, &id)).unwrap();
    (arena, rollup, root, index)
}

/// A node as both views can answer it: an index keeps no link count for a
/// directory, and spells the kinds it does not name (sockets, pipes,
/// devices) as one.
fn comparable(mut node: Node) -> Node {
    if node.kind == Kind::Dir {
        node.nlink = 0;
    }
    if !matches!(node.kind, Kind::Dir | Kind::File | Kind::Symlink) {
        node.kind = Kind::Unknown;
    }
    node
}

fn assert_same_views(arena: &(impl TreeView + ?Sized), index: &(impl TreeView + ?Sized)) {
    assert_eq!(index.len(), arena.len());
    assert_eq!(index.root_path(), arena.root_path());
    assert_eq!(index.full_attrs(), arena.full_attrs());
    for id in 0..arena.len() {
        assert_eq!(
            comparable(index.node(id)),
            comparable(arena.node(id)),
            "{id}"
        );
        assert_eq!(index.name(id), arena.name(id), "{id}");
        assert_eq!(index.path(id), arena.path(id), "{id}");
        assert_eq!(index.child_dirs(id), arena.child_dirs(id), "{id}");
    }
}

fn json(rows: impl serde::Serialize) -> serde_json::Value {
    serde_json::to_value(rows).unwrap()
}

/// Every list query, its rows as JSON, on a view; long lists are cut,
/// which still compares their order.
fn answers(view: &(impl TreeView + ?Sized), full: bool) -> Vec<serde_json::Value> {
    let classes = Classes::vendored();
    let mut out = vec![
        json(query::top(view, &TopQuery::default()).entries),
        json(
            query::top(
                view,
                &TopQuery {
                    files: true,
                    limit: Some(100),
                    ..TopQuery::default()
                },
            )
            .entries,
        ),
        json(
            query::top(
                view,
                &TopQuery {
                    cut_through: true,
                    depth: Some(3),
                    ..TopQuery::default()
                },
            )
            .entries,
        ),
        json(
            query::tree(
                view,
                &TreeQuery {
                    depth: Some(3),
                    limit: Some(200),
                    ..TreeQuery::default()
                },
            )
            .entries,
        ),
        json(
            query::by_type(
                view,
                &ByTypeQuery {
                    classes: &classes,
                    examples: 3,
                    filters: query::Filters::default(),
                    limit: None,
                    size: query::SizeKind::Allocated,
                    sort: query::SortKey::Size,
                    reverse: false,
                },
            )
            .entries,
        ),
    ];
    let stale = StaleQuery {
        now: 4_102_444_800_000_000_000,
        older_than: DAY,
        min_size: 0,
        limit: Some(100),
        atime: full,
        ..StaleQuery::default()
    };
    out.push(json(query::stale(view, &stale).unwrap().entries));
    out
}

#[test]
fn p2_idx_03_the_index_reads_as_the_arena_it_was_written_from() {
    for attrs in [Attrs::Basic, Attrs::Full] {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let (arena, rollup, root, index) = fixture_index(&dir, attrs);
        let arena_view = ArenaView::new(&arena, &rollup, root);
        assert_same_views(&arena_view, &index);
        assert!(index.failure().is_none(), "{:?}", index.failure());
    }
}

#[test]
fn p2_idx_03_queries_on_the_index_equal_queries_on_the_arena() {
    for attrs in [Attrs::Basic, Attrs::Full] {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let (arena, rollup, root, index) = fixture_index(&dir, attrs);
        let arena_view = ArenaView::new(&arena, &rollup, root);
        let full = attrs == Attrs::Full;
        assert_eq!(answers(&index, full), answers(&arena_view, full));
        // Re-rooted at the root's first subdirectories, as a verb asked
        // about a path inside the scan reads it.
        for (dir, _) in arena_view.child_dirs(0).into_iter().take(2) {
            let on_index = Subtree::new(&index, dir);
            let on_arena = Subtree::new(&arena_view, dir);
            assert_same_views(&on_arena, &on_index);
            assert_eq!(answers(&on_index, full), answers(&on_arena, full), "{dir}");
        }
        assert!(index.failure().is_none(), "{:?}", index.failure());
    }
}

#[test]
fn p2_idx_03_a_subtree_reads_as_a_scan_of_that_directory() {
    let mut tree = MemProvider::new("/t");
    tree.file("a/b/c.txt", 10)
        .file("a/d.txt", 20)
        .file("e.txt", 5);
    let mut whole = Arena::new(Attrs::Basic);
    walk_with(&tree, Path::new("/t"), &WalkOptions::default(), |e| {
        whole.push(e).unwrap();
    })
    .unwrap();
    let whole_rollup = roll_up(&mut whole);
    let whole_view = ArenaView::new(&whole, &whole_rollup, PathBuf::from("/t"));
    let a = whole_view.child_dirs(0)[0].0;
    let sub = Subtree::new(&whole_view, a);
    let mut alone = Arena::new(Attrs::Basic);
    walk_with(&tree, Path::new("/t/a"), &WalkOptions::default(), |e| {
        alone.push(e).unwrap();
    })
    .unwrap();
    let alone_rollup = roll_up(&mut alone);
    let alone_view = ArenaView::new(&alone, &alone_rollup, PathBuf::from("/t/a"));
    assert_same_views(&alone_view, &sub);
}

#[test]
fn p2_idx_03_another_major_version_is_refused() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let file = &dir.join("v4.db");
    let db = Connection::open(file).unwrap();
    db.execute_batch(
        "CREATE TABLE scan_meta (key TEXT PRIMARY KEY, value); \
         INSERT INTO scan_meta VALUES ('index_version', '4.0');",
    )
    .unwrap();
    drop(db);
    match Index::open(file) {
        Err(CoreError::IndexVersion { found, .. }) => assert_eq!(found, "4.0"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn p2_idx_03_a_file_that_is_not_an_index_is_corrupt() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let file = &dir.join("x.db");
    fs::write(file, b"not a database, not even close to one, at all").unwrap();
    assert!(matches!(
        Index::open(file),
        Err(CoreError::IndexCorrupt { .. })
    ));
    // A database without the tables.
    let empty = &dir.join("empty.db");
    drop(Connection::open(empty).unwrap());
    assert!(matches!(
        Index::open(empty),
        Err(CoreError::IndexCorrupt { .. })
    ));
}

/// Writes a small index of `tree` under `dir` with id `id`, started at
/// `started_at`.
pub(crate) fn small_index(dir: &Path, tree: &MemProvider, id: &str, started_at: i64) -> PathBuf {
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(tree, tree.root_path(), &WalkOptions::default(), |e| {
        arena.push(e).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let id = ScanId::parse(id).unwrap();
    let meta = meta(id.clone(), tree.root_path(), started_at);
    IndexWriter::write(&arena, &rollup, &meta, dir).unwrap();
    index_path(dir, &id)
}

#[test]
fn p2_idx_03_a_path_with_uri_characters_opens() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let odd = &dir.join("a ?b#c%20d&mode=rw");
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(odd, &tree, "abcdef012345", 1);
    let index = Index::open(&file).unwrap();
    assert_eq!(index.meta().scan_id.as_str(), "abcdef012345");
    assert_eq!(index.len(), 2);
}

#[test]
fn p2_idx_03_selectors_read_as_latest_a_prefix_or_a_path() {
    assert_eq!(ScanSelector::parse("latest").unwrap(), ScanSelector::Latest);
    assert_eq!(
        ScanSelector::parse("a3f9").unwrap(),
        ScanSelector::Prefix("a3f9".to_owned())
    );
    assert_eq!(
        ScanSelector::parse("a3f9c0d1e2f3").unwrap(),
        ScanSelector::Prefix("a3f9c0d1e2f3".to_owned())
    );
    for path in ["./x.db", "x.db", "/tmp/scans/a3f9", "../a"] {
        assert_eq!(
            ScanSelector::parse(path).unwrap(),
            ScanSelector::File(PathBuf::from(path))
        );
    }
    // Too short, too long, not lowercase hex, or a word: none is a
    // selector.
    for bad in ["a3f", "a3f9c0d1e2f3a", "A3F9", "a3g9", "newest", ""] {
        assert!(
            matches!(ScanSelector::parse(bad), Err(CoreError::Selector(_))),
            "{bad:?}"
        );
    }
}

fn q<'a>(dir: &'a Path, path: Option<&'a Path>, cwd: &'a Path, now: i64) -> ScanQuery<'a> {
    ScanQuery {
        index_dir: dir,
        path,
        cwd,
        max_age_ns: 7 * DAY,
        now,
        trust: &[],
    }
}

#[test]
fn p2_idx_03_a_prefix_names_one_scan() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    tree.file("sub/x", 1).file("y", 2);
    small_index(&dir, &tree, "a3f9c0000001", 1);
    small_index(&dir, &tree, "a3f9c0000002", 2);
    small_index(&dir, &tree, "b1000000000a", 3);
    let cwd = Path::new("/elsewhere");
    let found = |sel: &str, path: Option<&Path>| {
        resolve_scan(
            &ScanSelector::parse(sel).unwrap(),
            &q(&dir, path, cwd, 4),
            |_| true,
        )
    };
    // Unique: the root when no path is given, wherever the command runs.
    let r = found("b100", None).unwrap().unwrap();
    assert_eq!(r.index.meta().scan_id.as_str(), "b1000000000a");
    assert_eq!(r.base, 0);
    // A path inside the root re-roots at it.
    let r = found("a3f9c0000002", Some(Path::new("/t/sub")))
        .unwrap()
        .unwrap();
    assert_eq!(r.index.path(r.base), b"sub");
    // Ambiguous, unknown, and a path outside the root.
    assert!(
        matches!(found("a3f9", None), Err(CoreError::Selector(m)) if m.contains("2 saved scans"))
    );
    assert!(matches!(
        found("cccc", None),
        Err(CoreError::ScanNotFound(_))
    ));
    assert!(matches!(
        found("b100", Some(Path::new("/u"))),
        Err(CoreError::ScanNotFound(m)) if m.contains("is not in scan b1000000000a")
    ));
    assert!(matches!(
        found("b100", Some(Path::new("/t/missing"))),
        Err(CoreError::ScanNotFound(_))
    ));
}

#[test]
fn p2_idx_03_a_path_names_an_index_file() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&dir, &tree, "c0ffee000000", 1);
    let cwd = file.parent().unwrap();
    let sel = ScanSelector::parse("./c0ffee000000.db").unwrap();
    let r = resolve_scan(&sel, &q(&dir, None, cwd, 2), |_| true)
        .unwrap()
        .unwrap();
    assert_eq!(r.index.meta().scan_id.as_str(), "c0ffee000000");
    let missing = ScanSelector::parse("./nothing.db").unwrap();
    assert!(matches!(
        resolve_scan(&missing, &q(&dir, None, cwd, 2), |_| true),
        Err(CoreError::ScanNotFound(_))
    ));
}

#[test]
fn p2_idx_03_latest_is_the_newest_usable_scan_holding_the_path() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut whole = MemProvider::new("/t");
    whole.file("sub/x", 1).file("y", 2);
    let mut sub = MemProvider::new("/t/sub");
    sub.file("x", 1);
    let mut other = MemProvider::new("/u");
    other.file("z", 1);
    small_index(&dir, &whole, "100000000000", 10 * DAY);
    small_index(&dir, &sub, "200000000000", 11 * DAY);
    small_index(&dir, &other, "300000000000", 12 * DAY);
    let latest = |path: &Path, now: i64, usable: &dyn Fn(&Index) -> bool| {
        resolve_scan(
            &ScanSelector::Latest,
            &q(&dir, Some(path), Path::new("/"), now),
            usable,
        )
        .unwrap()
    };
    let all = |_: &Index| true;
    // /t/sub is in both scans of /t: the newer one, rooted at it, wins.
    let r = latest(Path::new("/t/sub"), 12 * DAY, &all).unwrap();
    assert_eq!(r.index.meta().scan_id.as_str(), "200000000000");
    assert_eq!((r.base, r.stale), (0, false));
    // /t itself only in the older one, re-rooted nowhere.
    let r = latest(Path::new("/t"), 12 * DAY, &all).unwrap();
    assert_eq!(r.index.meta().scan_id.as_str(), "100000000000");
    // A scan the verb cannot use is passed over.
    let not_sub = |i: &Index| i.meta().scan_id.as_str() != "200000000000";
    let r = latest(Path::new("/t/sub"), 12 * DAY, &not_sub).unwrap();
    assert_eq!(r.index.meta().scan_id.as_str(), "100000000000");
    assert_eq!(r.index.path(r.base), b"sub");
    // Older than --max-age: still read, marked stale.
    let r = latest(Path::new("/t/sub"), 30 * DAY, &all).unwrap();
    assert!(r.stale);
    // A file in a scan is read too, found in its directory's id range.
    let r = latest(Path::new("/t/y"), 12 * DAY, &all).unwrap();
    assert_eq!(&*r.index.name(r.base), b"y");
    assert!(!r.index.node(r.base).is_dir());
    // No scan holds the path: none, so the verb scans.
    assert!(latest(Path::new("/v"), 12 * DAY, &all).is_none());
    assert!(latest(Path::new("/t/sub/new"), 12 * DAY, &all).is_none());
    // Without a path, the working directory.
    let r = resolve_scan(
        &ScanSelector::Latest,
        &q(&dir, None, Path::new("/u"), 12 * DAY),
        all,
    )
    .unwrap()
    .unwrap();
    assert_eq!(r.index.meta().scan_id.as_str(), "300000000000");
}

/// A copy of a small index, changed by `sql` through a connection that may
/// write anything, as whoever made a hostile file could.
fn hostile(dir: &Path, name: &str, sql: &str) -> PathBuf {
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&dir.join(name), &tree, "abcdef012345", 1);
    let db = Connection::open(&file).unwrap();
    db.execute_batch(sql).unwrap();
    drop(db);
    file
}

fn refused(file: &Path) -> String {
    match Index::open(file) {
        Err(CoreError::IndexCorrupt { message, .. }) => message,
        other => panic!("{}: {other:?}", file.display()),
    }
}

#[test]
fn p2_sec_01_a_hostile_index_is_refused_or_neutralised() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    // Views and triggers are switched off: the file opens, reads as the
    // index it was, and its views cannot be read.
    let file = hostile(
        &dir,
        "views",
        "CREATE VIEW peek AS SELECT sql FROM sqlite_schema; \
         CREATE TRIGGER t AFTER INSERT ON scan_meta BEGIN DELETE FROM dirs; END;",
    );
    let index = Index::open(&file).unwrap();
    assert_eq!(index.len(), 2);
    assert!(index.failure().is_none());
    let read = index
        .db()
        .query_row("SELECT count(*) FROM peek", [], |row| row.get::<_, i64>(0));
    assert!(
        read.unwrap_err().to_string().contains("prohibited"),
        "a view reads"
    );
    // A table the reader reads, made a view: refused, not followed.
    let file = hostile(
        &dir,
        "meta-view",
        "ALTER TABLE scan_meta RENAME TO real_meta; \
         CREATE VIEW scan_meta AS SELECT * FROM real_meta;",
    );
    assert!(refused(&file).contains("prohibited"));
    // A virtual table, however its statement is spelled: refused before
    // anything connects it. The bundled SQLite has no virtual table
    // modules to make one with (a system SQLite has), so the schema's row
    // is written as a hostile file's would be.
    for (name, kind, sql) in [
        (
            "virtual",
            "table",
            "CREATE VIRTUAL TABLE v USING rtree(id, a, b)",
        ),
        (
            "virtual-spelled",
            "TABLE",
            "create/* a */ -- b\n\tVirtual table v using rtree(id, a, b)",
        ),
    ] {
        let file = hostile(
            &dir,
            name,
            &format!(
                "PRAGMA writable_schema = ON; \
                 INSERT INTO sqlite_schema VALUES ('{kind}', 'v', 'v', 0, '{sql}');"
            ),
        );
        assert_eq!(
            refused(&file),
            "its schema has a virtual table, v",
            "{name}"
        );
    }
    // A large schema is refused once counted, a huge one while it loads.
    let mut tables = String::from("BEGIN;");
    for n in 0..300 {
        write!(tables, " CREATE TABLE t{n} (x);").unwrap();
    }
    tables.push_str(" COMMIT;");
    let file = hostile(&dir, "large", &tables);
    assert_eq!(refused(&file), "its schema has more than 256 objects");
    // 200,000 views, written as rows (made one by one, views take time
    // quadratic in their number).
    let file = hostile(
        &dir,
        "huge",
        "PRAGMA writable_schema = ON; \
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 199999) \
         INSERT INTO sqlite_schema \
         SELECT 'view', 'v' || i, 'v' || i, 0, 'CREATE VIEW v' || i || ' AS SELECT ' || i FROM n;",
    );
    let started = std::time::Instant::now();
    assert_eq!(refused(&file), "its schema has more than 256 objects");
    let stopped = started.elapsed();
    let all = Connection::open(&file).unwrap();
    let started = std::time::Instant::now();
    all.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
        .unwrap();
    let loaded = started.elapsed();
    assert!(
        stopped * 10 < loaded,
        "stopping took {stopped:?}, loading the whole schema {loaded:?}"
    );
}

/// An index file may come from anyone, and a `-wal` beside it is more of its
/// input (RUSTSEC-2026-0459: SQLite before 3.54 returned uninitialized memory
/// for a database opened with a `-wal` of another page size), so a saved
/// scan's `-wal` must never be read.
/// The pair is whoever made a hostile file's: an index in WAL mode with a
/// change committed to its `-wal` alone, which a plain open does see.
#[test]
fn p2_sec_01_a_saved_scans_wal_is_never_read() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&dir.join("wal"), &tree, "abcdef012345", 1);
    let saved = Index::open(&file).unwrap().meta().tool_version.clone();
    let db = Connection::open(&file).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0; \
         UPDATE scan_meta SET value = '9.9.9' WHERE key = 'tool_version';",
    )
    .unwrap();
    // Copied while the connection is open: closing it would checkpoint the
    // change into the file.
    let wal = |db: &Path| PathBuf::from(format!("{}-wal", db.display()));
    let copy = dir.join("copy.db");
    fs::copy(&file, &copy).unwrap();
    fs::copy(wal(&file), wal(&copy)).unwrap();
    drop(db);
    let written = fs::read(wal(&copy)).unwrap();
    assert!(!written.is_empty());

    assert!(super::uri(&copy).ends_with("?mode=ro&immutable=1"));
    let index = Index::open(&copy).unwrap();
    assert_eq!(index.meta().tool_version, saved, "the -wal was read");
    drop(index);
    assert_eq!(
        fs::read(wal(&copy)).unwrap(),
        written,
        "the -wal was touched"
    );

    let plain = Connection::open(&copy).unwrap();
    let seen: String = plain
        .query_row(
            "SELECT value FROM scan_meta WHERE key = 'tool_version'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(seen, "9.9.9", "the -wal held no change to ignore");
}

#[test]
fn p2_sec_01_an_index_past_the_limits_is_refused() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    // One statement past the parser's limit.
    let long = format!(
        "CREATE TABLE long (x DEFAULT '{}');",
        "x".repeat(usize::try_from(super::SQL_LENGTH).unwrap())
    );
    let file = hostile(&dir, "long", &long);
    assert!(refused(&file).contains("too big"), "{}", refused(&file));
    // A value past the reader's limit reads as a damaged entry.
    let file = hostile(
        &dir,
        "big-name",
        &format!(
            "UPDATE files SET name = zeroblob({}) WHERE id = 1;",
            super::VALUE_LENGTH + 1
        ),
    );
    let index = Index::open(&file).unwrap();
    let _ = index.node(1);
    assert!(index.failure().unwrap().contains("too big"));
    // tool_version names a duscope version.
    for (name, value) in [("no-tool", None), ("odd-tool", Some("evil"))] {
        let sql = match value {
            None => "DELETE FROM scan_meta WHERE key = 'tool_version';".to_owned(),
            Some(v) => format!("UPDATE scan_meta SET value = '{v}' WHERE key = 'tool_version';"),
        };
        let file = hostile(&dir, name, &sql);
        assert!(refused(&file).contains("tool_version"), "{name}");
    }
}

#[test]
fn p2_sec_01_tool_versions_are_versions() {
    for good in ["0.2.0", "1.10.3", "0.2.0-rc.1", "0.0.0+abc"] {
        assert!(super::is_version(good), "{good}");
    }
    for bad in ["", "0.2", "0.2.0.1", "v0.2.0", "0..1", "a.b.c", "0.2.x"] {
        assert!(!super::is_version(bad), "{bad}");
    }
}

/// A copy of a small index whose table `table` is made again from its own
/// statement as `change` rewrites it, rows and all, as whoever made a
/// hostile file could.
fn remade(dir: &Path, name: &str, table: &str, change: impl Fn(&str) -> String) -> PathBuf {
    let file = hostile(dir, name, "");
    let db = Connection::open(&file).unwrap();
    let sql: String = db
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE name = ?1",
            [table],
            |row| row.get(0),
        )
        .unwrap();
    let changed = change(&sql);
    assert_ne!(changed, sql, "{name}");
    db.execute_batch(&format!(
        "ALTER TABLE {table} RENAME TO old; {changed}; \
         INSERT INTO {table} SELECT * FROM old; DROP TABLE old;"
    ))
    .unwrap();
    drop(db);
    file
}

/// A copy of a small index, changed by `sql`, with `rows` (type, name and
/// statement) then written into its schema as they stand: a schema no
/// `SQLite` writes, which loads all the same.
fn planted(dir: &Path, name: &str, sql: &str, rows: &[(&str, &str, &str)]) -> PathBuf {
    let file = hostile(dir, name, sql);
    let db = Connection::open(&file).unwrap();
    db.execute_batch("PRAGMA writable_schema = ON;").unwrap();
    for (kind, object, statement) in rows {
        db.execute(
            "INSERT INTO sqlite_schema VALUES (?1, ?2, ?2, 0, ?3)",
            [kind, object, statement],
        )
        .unwrap();
    }
    drop(db);
    file
}

/// Asserts that `file`, a hostile scan of `/t` (id `abcdef012345`, started
/// at 1) alone in its index directory's `scans`, is refused `index_corrupt`
/// with `message` wherever a verb meets it: opened, named by its id as
/// `summary` and `top` name it with `--scan`, and as `latest`, which reads
/// an honest, older scan of the same root put beside it instead.
fn refused_everywhere(file: &Path, message: &str) {
    assert_eq!(refused(file), message, "{}", file.display());
    let dir = file.parent().unwrap().parent().unwrap();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    small_index(dir, &tree, "000000000001", 0);
    let at = |path| q(dir, Some(Path::new(path)), Path::new("/"), DAY);
    let named = resolve_scan(
        &ScanSelector::Prefix("abcdef".to_owned()),
        &at("/t"),
        |_| true,
    );
    match named {
        Err(CoreError::IndexCorrupt { message: m, .. }) => assert_eq!(m, message),
        other => panic!("{}: {other:?}", file.display()),
    }
    let latest = resolve_scan(&ScanSelector::Latest, &at("/t/x"), |_| true)
        .unwrap()
        .unwrap();
    assert_eq!(latest.index.meta().scan_id.as_str(), "000000000001");
}

/// `scan_meta.key` made a generated column is refused as `value` is, and
/// before a row is read: the version, the first row an open reads, is read
/// by its key, which would run the expression. An expression that fails
/// when it runs (`abs` of the least integer overflows) proves the order:
/// the file is refused for its shape, not for the expression's error.
#[test]
fn p5_sec_11_a_generated_meta_key_is_refused_before_a_row_is_read() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let failing = "CASE WHEN plain_key IS NULL THEN NULL ELSE abs(-9223372036854775808) END";
    for (name, expression) in [("plain", "plain_key"), ("failing", failing)] {
        let file = hostile(
            &dir,
            &format!("generated-meta-key-{name}"),
            &format!(
                "ALTER TABLE scan_meta RENAME COLUMN key TO plain_key; \
                 ALTER TABLE scan_meta ADD COLUMN key TEXT \
                 GENERATED ALWAYS AS ({expression}) VIRTUAL;"
            ),
        );
        refused_everywhere(&file, "scan_meta.key is a generated column");
        if name == "failing" {
            let read = Connection::open(&file)
                .unwrap()
                .query_row(
                    "SELECT value FROM scan_meta WHERE key = 'index_version'",
                    [],
                    |row| row.get::<_, rusqlite::types::Value>(0),
                )
                .unwrap_err();
            assert_eq!(read.to_string(), "integer overflow", "the expression runs");
        }
    }
}

/// A generated column runs its expression for every row read, so a column
/// the reader reads is held to the type the writer declares, and never
/// generated: `dirs.name` and `files.allocated` made generated
/// columns over themselves, renamed, are refused before a row is read.
#[test]
fn p5_sec_11_a_generated_or_retyped_column_is_refused() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for (name, table, column, declared) in [
        ("generated-dirs-name", "dirs", "name", "BLOB"),
        ("generated-files-allocated", "files", "allocated", "INTEGER"),
        ("generated-meta-value", "scan_meta", "value", ""),
    ] {
        let file = hostile(
            &dir,
            name,
            &format!(
                "ALTER TABLE {table} RENAME COLUMN {column} TO plain_{column}; \
                 ALTER TABLE {table} ADD COLUMN {column} {declared} \
                 GENERATED ALWAYS AS (plain_{column}) VIRTUAL;"
            ),
        );
        refused_everywhere(&file, &format!("{table}.{column} is a generated column"));
    }
    let file = remade(&dir, "retyped", "dirs", |sql| {
        sql.replacen("name              BLOB", "name TEXT", 1)
    });
    refused_everywhere(&file, "dirs.name is declared TEXT, not BLOB");
    let file = remade(&dir, "defaulted", "files", |sql| {
        sql.replacen(
            "allocated INTEGER NOT NULL",
            "allocated INTEGER NOT NULL DEFAULT 0",
            1,
        )
    });
    refused_everywhere(
        &file,
        "files.allocated is not declared as the index format declares it",
    );
    let file = hostile(&dir, "dropped", "ALTER TABLE files DROP COLUMN ext;");
    refused_everywhere(&file, "files has no column ext");
}

/// A block of 256 ids is one range of the rowid; without it each block
/// read scans the whole table. `id` must be the rowid of `dirs`,
/// `files` and `shared_members`, however else a key is declared.
#[test]
fn p5_sec_11_a_table_without_its_integer_primary_key_is_refused() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let key = "INTEGER PRIMARY KEY";
    for (name, table, with) in [
        ("files-no-key", "files", "INTEGER"),
        ("files-int-key", "files", "INT PRIMARY KEY"),
        ("files-descending-key", "files", "INTEGER PRIMARY KEY DESC"),
        ("files-unique", "files", "INTEGER UNIQUE"),
        ("dirs-no-key", "dirs", "INTEGER"),
        ("shared-no-key", "shared_members", "INTEGER"),
    ] {
        let file = remade(&dir, name, table, |sql| sql.replacen(key, with, 1));
        refused_everywhere(&file, &format!("{table}.id is not its INTEGER PRIMARY KEY"));
    }
    let file = remade(&dir, "files-without-rowid", "files", |sql| {
        format!("{sql} WITHOUT ROWID")
    });
    refused_everywhere(&file, "files.id is not its INTEGER PRIMARY KEY");
}

/// Whether an object is a virtual table is `SQLite`'s reading of its
/// statement, whatever the statement's spelling (such as a vertical tab
/// among the blanks), and the table is refused before any module could
/// connect it, whether one of the reader's names or another.
#[test]
fn p5_sec_11_a_virtual_table_is_refused_however_spelled() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for (name, sql, (kind, object, statement)) in [
        (
            "vertical-tab",
            "",
            ("table", "v", "CREATE \x0bVIRTUAL TABLE v USING fts4(x)"),
        ),
        (
            "every-blank",
            "",
            (
                "TABLE",
                "v",
                "create \t\n\x0c\r\x0bvirtual\t\x0btable\n\x0bv using fts5(x)",
            ),
        ),
        (
            "comments",
            "",
            (
                "Table",
                "v",
                "CREATE/* a */VIRTUAL-- b\nTABLE v USING rtree(id, a, b)",
            ),
        ),
        (
            "quoted",
            "",
            ("table", "v'x", "CREATE VIRTUAL TABLE \"v'x\" USING fts4(x)"),
        ),
        (
            "files",
            "DROP TABLE files;",
            (
                "table",
                "files",
                "CREATE VIRTUAL TABLE files USING fts4(id, name)",
            ),
        ),
        (
            "scan-meta",
            "DROP TABLE scan_meta;",
            (
                "table",
                "scan_meta",
                "CREATE VIRTUAL TABLE scan_meta USING fts4(key, value)",
            ),
        ),
    ] {
        let file = planted(&dir, name, sql, &[(kind, object, statement)]);
        refused_everywhere(&file, &format!("its schema has a virtual table, {object}"));
    }
    // Where SQLite has its full-text module, as a build with
    // libsqlite3-sys's default flags (a `cargo install` from crates.io)
    // does, a real one over the file's data, `scan_volumes` among them,
    // spelt with a blank no reading of the text expects, or typed `table`
    // and a NUL more. This repository's builds leave the module out
    // (`.cargo/config.toml`'s `LIBSQLITE3_FLAGS`, which a build with the
    // defaults sets empty), and stop here; a build that should have it
    // must.
    let fts4 = Connection::open_in_memory()
        .unwrap()
        .execute_batch("CREATE VIRTUAL TABLE t USING fts4(x);")
        .is_ok();
    let modules =
        !option_env!("LIBSQLITE3_FLAGS").is_some_and(|f| f.contains("-USQLITE_ENABLE_FTS3"));
    assert_eq!(
        fts4,
        modules,
        "the full-text module, built with {:?}",
        option_env!("LIBSQLITE3_FLAGS")
    );
    if !fts4 {
        return;
    }
    let spelt = "PRAGMA writable_schema = ON; \
         UPDATE sqlite_schema SET sql = replace(sql, 'CREATE VIRTUAL', 'CREATE ' || char(11) || 'VIRTUAL') \
         WHERE type = 'table' AND sql LIKE 'CREATE VIRTUAL%';";
    for (name, sql, object) in [
        (
            "fts4-beside",
            "CREATE VIRTUAL TABLE v USING fts4(x); INSERT INTO v VALUES ('hello from fts4');",
            "v",
        ),
        (
            "fts4-volumes",
            "ALTER TABLE scan_volumes RENAME TO real_volumes; \
             CREATE VIRTUAL TABLE scan_volumes USING fts4(mount_point, fs_type, read_only, \
             entered, reason, total_bytes, free_bytes, options, dev, case_sensitive, normalization); \
             INSERT INTO scan_volumes SELECT mount_point, fs_type, read_only, entered, reason, \
             total_bytes, free_bytes, options, dev, case_sensitive, normalization FROM real_volumes;",
            "scan_volumes",
        ),
    ] {
        let file = hostile(&dir, name, &format!("{sql} {spelt}"));
        refused_everywhere(&file, &format!("its schema has a virtual table, {object}"));
        let nul = format!(
            "{sql} PRAGMA writable_schema = ON; \
             UPDATE sqlite_schema SET type = {NUL_TABLE} WHERE name = '{object}';"
        );
        let file = hostile(&dir, &format!("{name}-nul"), &nul);
        refused_everywhere(&file, &format!("its schema has a virtual table, {object}"));
    }
}

/// `table`, a NUL and `x`, as an `SQLite` text: a type `SQLite` reads as
/// `table`.
const NUL_TABLE: &str = "CAST(x'7461626c650078' AS TEXT)";

/// While the schema loads, `SQLite` holds each row's type and names to the
/// statement it parses as C strings compare, in any case and up to a NUL:
/// a row typed `table` and a NUL more is a table to it,
/// and was none to a reading of the row's text, which held it to nothing.
/// Each row is held to the bytes `SQLite` writes before a row of data is
/// read: a `dirs` with a generated `name`, a `files` with a generated
/// `allocated` and a virtual `scan_volumes`, each typed so, are refused,
/// and so is a type in another case, a NUL in a name or a table's name. A
/// type with more bytes and no NUL, `SQLite` refuses as it loads.
#[test]
fn p5_sec_11_a_schema_row_is_held_to_its_bytes() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let generated = |table: &str, column: &str, declared: &str| {
        format!(
            "ALTER TABLE {table} RENAME COLUMN {column} TO plain_{column}; \
             ALTER TABLE {table} ADD COLUMN {column} {declared} \
             GENERATED ALWAYS AS (plain_{column}) VIRTUAL; \
             PRAGMA writable_schema = ON; \
             UPDATE sqlite_schema SET type = {NUL_TABLE} WHERE name = '{table}';"
        )
    };
    let nul_type = r#"its schema has an object of type "table\x00x""#;
    let retyped = |set: &str| {
        format!("PRAGMA writable_schema = ON; UPDATE sqlite_schema SET {set} WHERE name = 'dirs';")
    };
    for (name, sql, message) in [
        ("nul-dirs", generated("dirs", "name", "BLOB"), nul_type),
        (
            "nul-files",
            generated("files", "allocated", "INTEGER"),
            nul_type,
        ),
        (
            "nul-volumes",
            format!(
                "DROP TABLE scan_volumes; PRAGMA writable_schema = ON; \
                 INSERT INTO sqlite_schema VALUES ({NUL_TABLE}, 'scan_volumes', 'scan_volumes', \
                 0, 'CREATE VIRTUAL TABLE scan_volumes USING fts4(mount_point, fs_type)');"
            ),
            "its schema has a virtual table, scan_volumes",
        ),
        (
            "other-case",
            retyped("type = 'Table'"),
            r#"its schema has an object of type "Table""#,
        ),
        (
            "nul-name",
            retyped("name = CAST(x'646972730078' AS TEXT)"),
            r#"its schema names an object "dirs\x00x""#,
        ),
        (
            "nul-table-name",
            retyped("tbl_name = CAST(x'646972730078' AS TEXT)"),
            r#"its schema has an object dirs on "dirs\x00x""#,
        ),
        (
            "blob-type",
            retyped("type = CAST('table' AS BLOB)"),
            "its schema has an object of type that is not text",
        ),
    ] {
        let file = hostile(&dir, name, &sql);
        refused_everywhere(&file, message);
    }
    let file = hostile(&dir, "more-bytes", &retyped("type = 'tablex'"));
    let message = refused(&file);
    assert!(
        message.starts_with("malformed database schema (dirs)"),
        "{message}"
    );
}

/// The minor rule: a later minor adds plain nullable columns, tables and
/// indexes, and such a file opens and reads as the one it was made from.
/// An added column that is not plain and nullable is refused.
#[test]
fn p5_sec_11_a_later_minor_still_opens() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    tree.file("a/x", 10).file("a/y", 20).file("b/z", 30);
    let file = small_index(&dir, &tree, "abcdef012345", 1);
    let plain = Index::open(&file).unwrap();
    let later = changed_copy(
        &file,
        "later",
        "ALTER TABLE dirs ADD COLUMN later INTEGER; \
         ALTER TABLE files ADD COLUMN note TEXT; \
         ALTER TABLE scan_meta ADD COLUMN set_by BLOB; \
         CREATE TABLE later_table (id INTEGER PRIMARY KEY, x TEXT NOT NULL DEFAULT '', \
             y AS (x || x)); \
         CREATE INDEX files_note ON files (note); \
         UPDATE files SET note = 'n';",
    );
    assert!(answers(&later, false) == answers(&plain, false));
    assert!(later.failure().is_none(), "{:?}", later.failure());
    for (name, sql, message) in [
        (
            "not-null",
            "ALTER TABLE dirs ADD COLUMN later INTEGER NOT NULL DEFAULT 0;",
            "dirs.later is not a plain nullable column",
        ),
        (
            "default",
            "ALTER TABLE files ADD COLUMN later DEFAULT 1;",
            "files.later is not a plain nullable column",
        ),
        (
            "generated",
            "ALTER TABLE files ADD COLUMN later AS (name || name);",
            "files.later is not a plain nullable column",
        ),
    ] {
        let file = hostile(&dir, name, sql);
        refused_everywhere(&file, message);
    }
}

/// A 3.0 file saved before `dirs.ctime`, `files.ctime` and `files.nlink`
/// took NULL declares them `NOT NULL` and lacks `times_absent` and
/// `size_measure`: it opens, and reads as the file it was made from, as a
/// scan whose source left nothing out and held both sizes. A column the
/// format declares `NOT NULL` that a file lets hold NULL is still refused.
#[test]
fn p5_core_32a_a_3_0_file_saved_before_the_nullable_columns_opens() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    tree.file("a/x", 10).file("a/y", 20).file("b/z", 30);
    let file = small_index(&dir, &tree, "abcdef012345", 1);
    let plain = Index::open(&file).unwrap();
    let copy = file.with_file_name("before.db");
    fs::copy(&file, &copy).unwrap();
    let db = Connection::open(&copy).unwrap();
    for (table, columns) in [
        ("dirs", &["ctime             INTEGER"][..]),
        ("files", &["ctime     INTEGER", "nlink     INTEGER"]),
    ] {
        let schema = |kind: &str| -> Vec<String> {
            let mut stmt = db
                .prepare(
                    "SELECT sql FROM sqlite_schema WHERE type = ?1 AND tbl_name = ?2 \
                     AND sql IS NOT NULL",
                )
                .unwrap();
            stmt.query_map([kind, table], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let mut sql = schema("table").remove(0);
        for column in columns {
            let before = sql.clone();
            sql = sql.replacen(&format!("{column},"), &format!("{column} NOT NULL,"), 1);
            assert_ne!(sql, before, "{table}: {column}");
        }
        let indexes = schema("index");
        db.execute_batch(&format!(
            "ALTER TABLE {table} RENAME TO old; {sql}; \
             INSERT INTO {table} SELECT * FROM old; DROP TABLE old; {};",
            indexes.join("; ")
        ))
        .unwrap();
    }
    db.execute_batch("DELETE FROM scan_meta WHERE key IN ('times_absent', 'size_measure');")
        .unwrap();
    let not_null: Vec<String> = db
        .prepare(
            "SELECT m.name || '.' || c.name FROM sqlite_schema AS m, pragma_table_info(m.name) AS c \
             WHERE m.name IN ('dirs', 'files') AND c.name IN ('ctime', 'nlink') AND c.\"notnull\" \
             ORDER BY 1",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(not_null, ["dirs.ctime", "files.ctime", "files.nlink"]);
    drop(db);
    let before = Index::open(&copy).unwrap();
    assert!(answers(&before, false) == answers(&plain, false));
    assert!(before.failure().is_none(), "{:?}", before.failure());
    assert!(!before.times_absent() && before.holds_ctimes());
    assert_eq!(before.size_measure(), None);
    for id in 0..before.len() {
        assert_eq!(before.node(id), plain.node(id), "{id}");
        assert!(before.node(id).ctime().is_some(), "{id}");
    }
    let file = remade(&dir, "nullable-mtime", "files", |sql| {
        sql.replacen("mtime     INTEGER NOT NULL,", "mtime     INTEGER,", 1)
    });
    refused_everywhere(
        &file,
        "files.mtime is not declared as the index format declares it",
    );
}

/// A scan dated in the future would be the newest of its root for as
/// long as the date lies ahead (a scan planted with 2^63 - 1): one whose
/// start or end lies past now by more than the clock's skew is never the
/// latest, and an honest, older scan of the same path is. Named by its
/// id, it still opens.
#[test]
fn p5_sec_11_a_scan_dated_in_the_future_is_never_the_latest() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let skew = crate::index::CLOCK_SKEW_NS;
    let now = 10 * DAY;
    let latest = |index_dir: &Path| {
        resolve_scan(
            &ScanSelector::Latest,
            &q(index_dir, Some(Path::new("/t/x")), Path::new("/"), now),
            |_| true,
        )
        .unwrap()
        .unwrap()
        .index
        .meta()
        .scan_id
        .as_str()
        .to_owned()
    };
    for (name, started_at, finished_at, wins) in [
        ("finished-ahead", now - DAY, now + skew + 1, false),
        ("started-ahead", now + skew + 1, now + skew + 2, false),
        ("planted", i64::MAX, i64::MAX, false),
        ("within-the-skew", now - DAY, now + skew, true),
    ] {
        let index_dir = dir.join(name);
        small_index(&index_dir, &tree, "000000000001", now - 2 * DAY);
        let file = small_index(&index_dir, &tree, "abcdef012345", 0);
        Connection::open(&file)
            .unwrap()
            .execute_batch(&format!(
                "UPDATE scan_meta SET value = {started_at} WHERE key = 'started_at'; \
                 UPDATE scan_meta SET value = {finished_at} WHERE key = 'finished_at';"
            ))
            .unwrap();
        let expected = if wins { "abcdef012345" } else { "000000000001" };
        assert_eq!(latest(&index_dir), expected, "{name}");
        let named = resolve_scan(
            &ScanSelector::Prefix("abcdef".to_owned()),
            &q(&index_dir, Some(Path::new("/t")), Path::new("/"), now),
            |_| true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(named.index.meta().finished_at, finished_at, "{name}");
    }
}

/// A copy of a small index with `n` views written into its schema as rows,
/// each selecting `terms` calls of `max()` over 120 literals (about 245
/// bytes each), after the rows of `first`: a schema whose cost is in what
/// the parser builds and keeps.
fn views(dir: &Path, name: &str, first: &[(&str, &str, &str)], n: u32, terms: usize) -> PathBuf {
    let file = planted(dir, name, "", first);
    let term = format!("max({})", vec!["1"; 120].join(","));
    let body = vec![term.as_str(); terms].join(", ");
    let db = Connection::open(&file).unwrap();
    db.execute_batch("PRAGMA writable_schema = ON;").unwrap();
    db.execute(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?1 - 1) \
         INSERT INTO sqlite_schema \
         SELECT 'view', 'hv' || i, 'hv' || i, 0, 'CREATE VIEW hv' || i || ' AS SELECT ' || ?2 \
         FROM n",
        rusqlite::params![n, body],
    )
    .unwrap();
    drop(db);
    file
}

/// The schema's cost is bounded while it loads, before its objects are
/// counted: each statement's by the longest value the connection
/// reads and the parser's limit on a statement's length, both 4 KiB, and
/// their number by the load's budget of steps, which a statement that
/// fails to parse does not lift. 3,000 views of 59 KB, and 230, are
/// refused at the first, too long to read; 3,000 just under the parser's
/// limit behind a row that fails, and 3,000 small ones, are each stopped by
/// that budget, at its 21st call of the progress handler (20 calls of 100
/// steps), and refused; 256 objects still open. The clock is a backstop.
#[test]
fn p5_sec_11_a_schema_of_large_views_is_refused_within_the_load_budget() {
    use std::sync::atomic::Ordering::Relaxed;
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let too_many = "its schema has more than 256 objects";
    let limit = usize::try_from(super::SQL_LENGTH).unwrap();
    // Stopped while it loads: the progress handler's calls counted, on a
    // connection made as `Index::open` makes it.
    let quickly = |file: &Path| {
        let started = std::time::Instant::now();
        let mut db = super::connect(file).unwrap();
        let calls = std::sync::Arc::default();
        let stopped = super::check_schema(&mut db, &calls).err();
        assert_eq!(stopped.as_deref(), Some(too_many));
        let calls = calls.load(Relaxed);
        assert_eq!(calls, 21, "the load stopped at the budget's 21st call");
        assert_eq!(refused(file), too_many);
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
    };
    // Views of about 59 KB each: the first is longer
    // than the connection reads, however many follow.
    let too_long = "string or blob too big";
    for n in [3000, 230] {
        let started = std::time::Instant::now();
        let file = views(&dir, &format!("views-{n}"), &[], n, 240);
        let mut db = super::connect(&file).unwrap();
        let calls = std::sync::Arc::default();
        let stopped = super::check_schema(&mut db, &calls).err();
        assert_eq!(stopped.as_deref(), Some(too_long), "{n}");
        assert!(calls.load(Relaxed) <= 1, "{n}: {calls:?} calls");
        refused_everywhere(&file, too_long);
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
    }
    // Just under the parser's limit, behind a row that fails to parse,
    // past which SQLite no longer counts the objects it loads.
    let terms = limit / 246 - 1;
    let first = [("table", "bad", "CREATE TABLE bad (")];
    let file = views(&dir, "views-after-bad", &first, 3000, terms);
    quickly(&file);
    refused_everywhere(&file, too_many);
    // Small ones, stopped while they load.
    let file = views(&dir, "views-small", &[], 3000, 1);
    quickly(&file);
    refused_everywhere(&file, too_many);
    // 256 objects, the small index's 16 and 240 tables, open; 257 do not.
    for (n, opens) in [(240, true), (241, false)] {
        let mut tables = String::from("BEGIN;");
        for t in 0..n {
            write!(tables, " CREATE TABLE t{t} (x);").unwrap();
        }
        tables.push_str(" COMMIT;");
        let file = hostile(&dir, &format!("tables-{n}"), &tables);
        let objects: i64 = Connection::open(&file)
            .unwrap()
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .unwrap();
        assert_eq!(objects, 16 + n, "the small index's objects");
        match Index::open(&file) {
            Ok(_) => assert!(opens, "{n}"),
            Err(CoreError::IndexCorrupt { message, .. }) => {
                assert!(!opens, "{n}: {message}");
                assert_eq!(message, too_many);
            }
            Err(e) => panic!("{e:?}"),
        }
    }
}

/// `n` as an `SQLite` varint.
fn varint(mut n: u64) -> Vec<u8> {
    let mut out = vec![u8::try_from(n & 0x7f).unwrap()];
    n >>= 7;
    while n > 0 {
        out.push(u8::try_from(n & 0x7f).unwrap() | 0x80);
        n >>= 7;
    }
    out.reverse();
    out
}

/// Makes the b-tree of `table` in the index at `file`, a table with a
/// rowid that fits in one leaf page, a graph of pages that lead back to
/// one another: its root an interior page
/// whose 500 cells and
/// right child all point at the next of `depth` such pages, the last of
/// which points at a copy of the leaf. Each page is well formed on its own;
/// a range read of the table meets the leaf's rows 501^(`depth` + 1)
/// times.
pub(crate) fn page_loop(file: &Path, table: &str, depth: usize) {
    let db = Connection::open(file).unwrap();
    let root: i64 = db
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = ?1",
            [table],
            |row| row.get(0),
        )
        .unwrap();
    let root = usize::try_from(root).unwrap();
    let last: i64 = db
        .query_row(&format!("SELECT max(rowid) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap();
    let last = u64::try_from(last).unwrap();
    drop(db);
    let mut data = fs::read(file).unwrap();
    let page_size = match u16::from_be_bytes([data[16], data[17]]) {
        1 => 65_536,
        size => usize::from(size),
    };
    let usable = page_size - usize::from(data[20]);
    let at = (root - 1) * page_size;
    assert_eq!(data[at], 0x0d, "{table}'s root is not a table leaf");
    let leaf = data[at..at + page_size].to_vec();
    let fanout = 500;
    let interior = |child: usize| {
        let child = u32::try_from(child).unwrap().to_be_bytes();
        let mut cell = child.to_vec();
        cell.extend(varint(last));
        let start = usable - fanout * cell.len();
        let mut page = vec![0u8; page_size];
        page[0] = 0x05;
        page[3..5].copy_from_slice(&u16::try_from(fanout).unwrap().to_be_bytes());
        page[5..7].copy_from_slice(&u16::try_from(start).unwrap().to_be_bytes());
        page[8..12].copy_from_slice(&child);
        for i in 0..fanout {
            let off = start + i * cell.len();
            page[off..off + cell.len()].copy_from_slice(&cell);
            page[12 + 2 * i..14 + 2 * i]
                .copy_from_slice(&u16::try_from(off).unwrap().to_be_bytes());
        }
        page
    };
    let first = data.len() / page_size + 1;
    data[at..at + page_size].copy_from_slice(&interior(first));
    for page in first..first + depth {
        data.extend(interior(page + 1));
    }
    data.extend(leaf);
    let pages = u32::try_from(data.len() / page_size).unwrap();
    data[28..32].copy_from_slice(&pages.to_be_bytes());
    data.copy_within(24..28, 92);
    fs::write(file, data).unwrap();
}

/// A statement runs under a step budget drawn from the file's pages, so a
/// `files` b-tree whose pages lead back to one another, which a range read
/// would follow for 10^8 copies of its rows and more, fails every
/// query that reads it within that budget, `index_corrupt`, whether the
/// scan is named or `latest`: `top --files` and the rest. Each open spends
/// no more steps than its budget, and one counting call more for each read
/// under way; the clock is a backstop.
#[test]
fn p5_sec_11_a_page_loop_is_stopped_within_its_budget() {
    use std::sync::atomic::Ordering::Relaxed;
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let file = hostile(&dir, "loop", "");
    page_loop(&file, "files", 2);
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let index_dir = file.parent().unwrap().parent().unwrap();
    small_index(index_dir, &tree, "000000000001", 0);
    let spent = |failure: Option<String>| {
        let failure = failure.unwrap();
        assert!(failure.starts_with("a read ran past "), "{failure}");
    };
    // At most the budget, and one call of the handler for each of the few
    // reads a verb has under way.
    let within = |index: &Index| {
        let steps = index.budget.steps.load(Relaxed);
        let limit = index.budget.limit.load(Relaxed);
        assert!(
            steps <= limit + (1 << 16),
            "{steps} steps, a budget of {limit}"
        );
    };
    let started = std::time::Instant::now();
    // `summary` and `top` of directories read `dirs` alone, and answer.
    let index = Index::open(&file).unwrap();
    let _ = query::summary(&index, &[]);
    let _ = query::top(&index, &TopQuery::default());
    assert!(index.failure().is_none());
    let files = TopQuery {
        files: true,
        ..TopQuery::default()
    };
    let _ = query::top(&index, &files);
    spent(index.failure());
    within(&index);
    let index = Index::open(&file).unwrap();
    let _ = answers(&index, false);
    spent(index.failure());
    within(&index);
    // `schema` counts the other tables' rows, a step each, where SQLite
    // would count a table with no index in one step that never ends.
    let counted = hostile(
        &dir,
        "loop-counted",
        "INSERT INTO shared_members VALUES (1, 1, NULL);",
    );
    page_loop(&counted, "shared_members", 2);
    match Index::open(&counted).unwrap().rows("shared_members") {
        Err(CoreError::IndexCorrupt { message, .. }) => spent(Some(message)),
        other => panic!("{other:?}"),
    }
    let at = q(index_dir, Some(Path::new("/t")), Path::new("/"), DAY);
    let latest = resolve_scan(&ScanSelector::Latest, &at, |_| true)
        .unwrap()
        .unwrap();
    assert_eq!(latest.index.meta().scan_id.as_str(), "abcdef012345");
    let _ = query::top(&latest.index, &files);
    spent(latest.index.failure());
    within(&latest.index);
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(30), "{took:?}");
}

/// A connection of the test's own under the step budget an index
/// connection runs under ([`super::Budget`]): the limit an empty file
/// earns (2^20 steps a run), or `limit` where one is given.
fn budgeted(limit: Option<u64>) -> (Connection, std::sync::Arc<super::Budget>) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut db = Connection::open_in_memory().unwrap();
    let budget = std::sync::Arc::new(super::Budget::default());
    super::Budget::install(&budget, &mut db, &Figures::new(0, None)).unwrap();
    assert_eq!(budget.limit.load(Relaxed), 1 << 20);
    if let Some(limit) = limit {
        budget.limit.store(limit, Relaxed);
    }
    (db, budget)
}

/// The numbers from 1 to `?1` that `?2` divides: a count that keeps one
/// number in `?2`, so that its rows come `?2` times the steps of one
/// number apart.
const SPACED: &str = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1) \
                      SELECT i FROM n WHERE i % ?2 = 0";

/// Reads `rows` to their end, running `between` after each row: how many
/// were read, and the error that stopped the read, if one did.
fn read_through(
    rows: &mut rusqlite::Rows<'_>,
    mut between: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<()>,
) -> (u64, Option<rusqlite::Error>) {
    let mut read = 0;
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                read += 1;
                if let Err(e) = between(row) {
                    return (read, Some(e));
                }
            }
            Ok(None) => return (read, None),
            Err(e) => return (read, Some(e)),
        }
    }
}

/// A run's steps are added up at each of its rows, and the run is stopped
/// once their total passes the limit, wherever the total lands: a run
/// whose rows come a few counting calls apart steps over the limit between
/// two rows, and is stopped there, with the limit an empty file earns and
/// with one no total of whole counting calls can land on; so is one whose
/// rows come a call apart. Each is stopped within the calls of the row
/// that passed the limit, and one more.
#[test]
fn p5_test_08b_a_run_whose_steps_pass_the_limit_between_two_rows_is_stopped() {
    use std::sync::atomic::Ordering::Relaxed;
    let call = u64::from(super::BUDGET_STEPS.unsigned_abs());
    for (limit, every) in [(None, 250), (Some((1 << 20) + call / 2), 250), (None, 20)] {
        let (db, budget) = budgeted(limit);
        let limit = budget.limit.load(Relaxed);
        let mut stmt = db.prepare(SPACED).unwrap();
        let mut rows = stmt.query([4_000_000, every]).unwrap();
        let (read, error) = read_through(&mut rows, |_| Ok(()));
        let steps = budget.steps.load(Relaxed);
        let Some(error) = error else {
            panic!("limit {limit}, every {every}: all {read} rows read, {steps} steps");
        };
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::OperationInterrupted),
            "{error}"
        );
        assert!(budget.spent.load(Relaxed));
        let said = budget.explain(error.to_string());
        assert!(
            said.starts_with(&format!("a read ran past {limit} steps")),
            "{said}"
        );
        // The rows came as far apart as asked: three calls or more each
        // for 250 numbers a row, a call or less for 20.
        let apart = steps / read;
        if every == 250 {
            assert!(apart >= 2 * call, "{apart} steps a row");
        } else {
            assert!(apart <= call, "{apart} steps a row");
        }
        // Stopped at the first count after the row that passed the limit.
        assert!(
            steps > limit && steps <= limit + apart + 2 * call,
            "limit {limit}: {steps} steps, {apart} a row"
        );
    }
}

/// Each run's steps are its own, kept by statement while other runs come
/// and go: a statement whose rows come a few counting calls apart, read
/// with another statement run to its end between each two, is stopped by
/// its own steps, before it has read its rows. Not all of them count:
/// SQLite makes a counting call on its way out of a step that returned a
/// row, after the row's trace, and the budget charges that call to the
/// next row's statement, the lookup between, whose end drops it. So a
/// lookup between the rows lets a statement run past the limit before it
/// is stopped, the further the closer its rows: a block's `files` rows,
/// with a directory's depth looked up between them (`Index::read_block`,
/// `depth_of`), come under a call apart, and most of their steps go
/// uncounted. This pins what holds today, for rows several calls apart.
#[test]
fn p5_test_08b_a_run_with_other_runs_between_its_rows_is_stopped_by_its_own_steps() {
    use std::sync::atomic::Ordering::Relaxed;
    for between in [false, true] {
        let (db, budget) = budgeted(None);
        db.execute_batch(
            "CREATE TABLE dirs (id INTEGER PRIMARY KEY, depth INTEGER); \
             INSERT INTO dirs VALUES (0, 0), (1, 1);",
        )
        .unwrap();
        let mut outer = db.prepare(SPACED).unwrap();
        let mut depth = db.prepare("SELECT depth FROM dirs WHERE id = ?1").unwrap();
        let mut rows = outer.query([4_000_000, 250]).unwrap();
        let (read, error) = read_through(&mut rows, |row| {
            if between {
                let i: i64 = row.get(0)?;
                depth.query_row([i % 2], |row| row.get::<_, Option<u32>>(0))?;
            }
            Ok(())
        });
        let Some(error) = error else {
            panic!("between {between}: all {read} rows read");
        };
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::OperationInterrupted),
            "between {between}: {error}"
        );
        assert!(budget.spent.load(Relaxed), "between {between}");
        // Stopped about where the limit falls, 2^20 steps at three calls
        // or more a row: some 340 rows, not the 16,000 there are.
        assert!(read < 1_000, "between {between}: {read} rows read");
    }
}

/// Makes the index at `file` claim `length` bytes it does not hold:
/// its length set past its end without writing,
/// a hole, and the page count in its header to match.
fn claim(file: &Path, length: u64) {
    use std::os::unix::fs::FileExt;
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(file)
        .unwrap();
    let mut head = [0u8; 100];
    f.read_exact_at(&mut head, 0).unwrap();
    let page_size = match u16::from_be_bytes([head[16], head[17]]) {
        1 => 65_536,
        size => u64::from(size),
    };
    let pages = u32::try_from(length / page_size).unwrap();
    head[28..32].copy_from_slice(&pages.to_be_bytes());
    head.copy_within(24..28, 92);
    f.write_all_at(&head, 0).unwrap();
    f.set_len(length).unwrap();
}

/// A page count follows a file's length and header, which a sparse file
/// sets as it likes (a page loop claiming 2^32 pages for 84 KB on disk
/// cost every verb 15 s, and more without end as the claim grew, until the
/// budget was cut to the pages its blocks and data hold). A hole holds no
/// data, so the page loop of [`page_loop`] claiming 1 TiB, 2^28 pages, over
/// its 100 KB is refused at open: by `Index::open`, and by `latest`, which
/// opens it first (its id sorts first, dated before an honest scan of the
/// same root) and goes on to the honest scan.
#[test]
fn p5_sec_11_a_page_loop_claiming_a_large_length_is_refused_at_open() {
    use std::os::unix::fs::MetadataExt;
    let env = TestEnv::new();
    let index_dir = env.tmp_dir().join("claimed");
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&index_dir, &tree, "000000000000", 0);
    page_loop(&file, "files", 2);
    claim(&file, 1 << 40);
    let pages: i64 = Connection::open(&file)
        .unwrap()
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .unwrap();
    assert_eq!(pages, 1 << 28, "the claimed pages");
    let held = fs::metadata(&file).unwrap().blocks() * 512;
    assert!(held < 1 << 20, "{held} bytes on disk: no hole");
    let started = std::time::Instant::now();
    let message = refused(&file);
    assert!(
        message.starts_with("it claims 268435456 pages of 4096 bytes, but the data it holds")
            && message.ends_with("fewer than half: a scan's file holds every page it claims"),
        "{message}"
    );
    tree.file("y", 1);
    small_index(&index_dir, &tree, "000000000001", DAY);
    let at = q(&index_dir, Some(Path::new("/t/y")), Path::new("/"), 2 * DAY);
    let latest = resolve_scan(&ScanSelector::Latest, &at, |_| true)
        .unwrap()
        .unwrap();
    assert_eq!(latest.index.meta().scan_id.as_str(), "000000000001");
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(10), "{took:?}");
    fs::remove_file(&file).unwrap();
}

/// `scan_meta` is read whole as a file opens, so its rows and their bytes
/// are bounded (values sharing one overflow chain of 1 MB
/// took an open to 1.4 GB): past 64 rows, or 2 MiB of keys and values, a
/// file is refused, while one with the keys a later minor may add opens.
#[test]
fn p5_sec_11_a_scan_meta_past_its_bounds_is_refused() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let keys = |n: u32| {
        format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {n}) \
             INSERT INTO scan_meta SELECT 'later_' || i, i FROM n;"
        )
    };
    let honest: i64 = Connection::open(hostile(&dir, "count", ""))
        .unwrap()
        .query_row("SELECT count(*) FROM scan_meta", [], |row| row.get(0))
        .unwrap();
    let room = u32::try_from(64 - honest).unwrap();
    let file = hostile(&dir, "later-keys", &keys(room));
    let later = Index::open(&file).unwrap();
    let plain = Index::open(&hostile(&dir, "plain", "")).unwrap();
    assert!(answers(&later, false) == answers(&plain, false));
    let file = hostile(&dir, "rows", &keys(room + 1));
    refused_everywhere(&file, "scan_meta has more than 64 rows");
    let file = hostile(
        &dir,
        "bytes",
        "INSERT INTO scan_meta VALUES ('later_1', zeroblob(1000000)), \
         ('later_2', zeroblob(1000000)), ('later_3', zeroblob(1000000));",
    );
    refused_everywhere(&file, "scan_meta holds more than 2097152 bytes");
}

/// `SQLite` varint at `at` in `data`: its value and the offset after it.
fn read_varint(data: &[u8], at: usize) -> (u64, usize) {
    let mut value = 0u64;
    for k in 0..9 {
        let byte = data[at + k];
        if k == 8 {
            return ((value << 8) | u64::from(byte), at + 9);
        }
        value = (value << 7) | u64::from(byte & 0x7f);
        if byte < 0x80 {
            return (value, at + k + 1);
        }
    }
    unreachable!()
}

/// The cells of the table b-tree whose root is page `root` in the file
/// `data`, in rowid order: each one's rowid, its bytes, and its payload's.
fn table_cells(data: &[u8], root: usize) -> Vec<(u64, Vec<u8>, usize)> {
    let page_size = match u16::from_be_bytes([data[16], data[17]]) {
        1 => 65_536,
        size => usize::from(size),
    };
    let usable = page_size - usize::from(data[20]);
    let u16_at = |at: usize| usize::from(u16::from_be_bytes([data[at], data[at + 1]]));
    let u32_at = |at: usize| {
        usize::try_from(u32::from_be_bytes(data[at..at + 4].try_into().unwrap())).unwrap()
    };
    let mut cells = Vec::new();
    let mut pages = vec![root];
    while let Some(page) = pages.pop() {
        let at = (page - 1) * page_size;
        let n = u16_at(at + 3);
        if data[at] == 0x05 {
            pages.extend((0..n).map(|i| u32_at(at + u16_at(at + 12 + 2 * i))));
            pages.push(u32_at(at + 8));
            continue;
        }
        assert_eq!(data[at], 0x0d, "page {page}");
        let (max_local, min_local) = (usable - 35, (usable - 12) * 32 / 255 - 23);
        for i in 0..n {
            let cell = at + u16_at(at + 8 + 2 * i);
            let (payload, after) = read_varint(data, cell);
            let (rowid, body) = read_varint(data, after);
            let payload = usize::try_from(payload).unwrap();
            let local = if payload <= max_local {
                payload
            } else {
                let k = min_local + (payload - min_local) % (usable - 4);
                (if k <= max_local { k } else { min_local }) + 4
            };
            cells.push((rowid, data[cell..body + local].to_vec(), payload));
        }
    }
    cells.sort();
    cells
}

/// Gives the last file of the index at `file` a name of about `near`
/// zero bytes, just as long as keeps the least of it in its cell, and
/// gives `files` `count` more rows after it, each a copy of its cell
/// pointing at the same overflow chain
/// as its own: each copy costs the file about 500 bytes and reads
/// back as the whole name. The b-tree is made again from its cells on
/// pages added to the file, its root page rewritten in place; the root
/// directory's ids and `n_entries` take the copies in first, and the
/// indexes on `files`, which the copies are not in, are dropped. Returns
/// the name's length.
fn shared_overflow(file: &Path, near: usize, count: u64) -> usize {
    let db = Connection::open(file).unwrap();
    let (root, last): (i64, i64) = db
        .query_row(
            "SELECT (SELECT rootpage FROM sqlite_schema WHERE name = 'files'), max(id) FROM files",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let root = usize::try_from(root).unwrap();
    let named = |length: usize| {
        db.execute(
            "UPDATE files SET name = zeroblob(?1) WHERE id = ?2",
            rusqlite::params![i64::try_from(length).unwrap(), last],
        )
        .unwrap();
        let data = fs::read(file).unwrap();
        let payload = table_cells(&data, root).last().unwrap().2;
        let usable = match u16::from_be_bytes([data[16], data[17]]) {
            1 => 65_536,
            size => usize::from(size),
        } - usize::from(data[20]);
        (payload, usable)
    };
    // The payload past its least local part, over the overflow pages'
    // room, leaves more than the most a cell keeps: SQLite keeps the least.
    let (payload, usable) = named(near);
    let (max_local, min_local) = (usable - 35, (usable - 12) * 32 / 255 - 23);
    let length = (near..near + usable)
        .find(|length| (payload - near + length - min_local) % (usable - 4) > max_local - min_local)
        .unwrap();
    named(length);
    let end = last + i64::try_from(count).unwrap();
    db.execute_batch(&format!(
        "DROP INDEX files_allocated; DROP INDEX files_dataless; \
         UPDATE dirs SET files_end = {end}, last_id = {end}, n_files = n_files + {count} \
         WHERE id = 0; \
         UPDATE scan_meta SET value = {end} + 1 WHERE key = 'n_entries';"
    ))
    .unwrap();
    drop(db);
    let mut data = fs::read(file).unwrap();
    let mut cells: Vec<(u64, Vec<u8>)> = table_cells(&data, root)
        .into_iter()
        .map(|(rowid, cell, _)| (rowid, cell))
        .collect();
    let (rowid, proto) = cells.last().unwrap().clone();
    assert_eq!(rowid, u64::try_from(last).unwrap());
    assert!(proto.len() < 600, "a cell of {} bytes", proto.len());
    let (_, after) = read_varint(&proto, 0);
    let (_, body) = read_varint(&proto, after);
    for k in 1..=count {
        let mut cell = proto[..after].to_vec();
        cell.extend(varint(rowid + k));
        cell.extend(&proto[body..]);
        cells.push((rowid + k, cell));
    }
    rebuild(&mut data, root, &cells);
    fs::write(file, data).unwrap();
    length
}

/// Makes the table b-tree whose root is page `root` in the file `data`
/// again from `cells` (each one's rowid and bytes, in rowid order): leaves
/// added to the file, under one interior page written over the root.
fn rebuild(data: &mut Vec<u8>, root: usize, cells: &[(u64, Vec<u8>)]) {
    let page_size = match u16::from_be_bytes([data[16], data[17]]) {
        1 => 65_536,
        size => usize::from(size),
    };
    let usable = page_size - usize::from(data[20]);
    let first = data.len() / page_size + 1;
    let mut added: Vec<Vec<u8>> = Vec::new();
    let mut children: Vec<(usize, u64)> = Vec::new();
    let mut leaves: Vec<Vec<&(u64, Vec<u8>)>> = vec![Vec::new()];
    let mut used = 8;
    for cell in cells {
        if used + 2 + cell.1.len() > usable {
            leaves.push(Vec::new());
            used = 8;
        }
        leaves.last_mut().unwrap().push(cell);
        used += 2 + cell.1.len();
    }
    for leaf in leaves {
        let mut page = vec![0u8; page_size];
        let mut end = usable;
        page[0] = 0x0d;
        page[3..5].copy_from_slice(&u16::try_from(leaf.len()).unwrap().to_be_bytes());
        for (i, (_, cell)) in leaf.iter().enumerate() {
            end -= cell.len();
            page[end..end + cell.len()].copy_from_slice(cell);
            page[8 + 2 * i..10 + 2 * i].copy_from_slice(&u16::try_from(end).unwrap().to_be_bytes());
        }
        page[5..7].copy_from_slice(&u16::try_from(end).unwrap().to_be_bytes());
        children.push((first + added.len(), leaf.last().unwrap().0));
        added.push(page);
    }
    // One interior root over the leaves.
    let at = (root - 1) * page_size;
    let mut page = vec![0u8; page_size];
    let (rest, right) = children.split_at(children.len() - 1);
    let mut end = usable;
    page[0] = 0x05;
    page[3..5].copy_from_slice(&u16::try_from(rest.len()).unwrap().to_be_bytes());
    page[8..12].copy_from_slice(&u32::try_from(right[0].0).unwrap().to_be_bytes());
    for (i, &(child, highest)) in rest.iter().enumerate() {
        let mut cell = u32::try_from(child).unwrap().to_be_bytes().to_vec();
        cell.extend(varint(highest));
        end -= cell.len();
        page[end..end + cell.len()].copy_from_slice(&cell);
        page[12 + 2 * i..14 + 2 * i].copy_from_slice(&u16::try_from(end).unwrap().to_be_bytes());
    }
    assert!(
        12 + 2 * rest.len() <= end,
        "one interior page holds the leaves"
    );
    page[5..7].copy_from_slice(&u16::try_from(end).unwrap().to_be_bytes());
    data[at..at + page_size].copy_from_slice(&page);
    for page in added {
        data.extend(page);
    }
    let pages = u32::try_from(data.len() / page_size).unwrap();
    data[28..32].copy_from_slice(&pages.to_be_bytes());
    data.copy_within(24..28, 92);
}

/// Names sharing one overflow chain, which a file holds at about 500 bytes
/// each, are refused at the first read of
/// one, before any is kept: a name past `NAME_BYTES` that the connection
/// reads, 4 KiB at most, as its row's, and a longer one, of
/// 60,000 bytes, as too long to read. 1,000 files of the name, in a file of
/// under 1 MB: a walk by node keeps no name, `tree` fails, and so does a
/// pass over the files by name.
#[test]
fn p5_sec_11_names_sharing_an_overflow_chain_are_refused_at_their_first_read() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for near in [4_000, 60_000] {
        let file = hostile(&dir, &format!("shared-{near}"), "");
        let length = shared_overflow(&file, near, 1000);
        assert!(fs::metadata(&file).unwrap().len() < 1 << 20);
        let refusal = if near < 4096 {
            assert!((4_000..4_062).contains(&length), "{length}");
            format!("files row 1: its name takes {length} bytes, more than 1024")
        } else {
            assert!((60_000..64_096).contains(&length), "{length}");
            "string or blob too big".to_owned()
        };
        let held = |index: &Index| {
            let blocks: usize = index
                .blocks
                .borrow()
                .iter()
                .flat_map(|b| &b.entries)
                .map(|(_, name)| name.len())
                .sum();
            let singles: usize = index
                .singles
                .borrow()
                .values()
                .map(|(_, name)| name.len())
                .sum();
            blocks + singles
        };
        let index = Index::open(&file).unwrap();
        assert_eq!(index.len(), 1002);
        for id in 0..index.len() {
            assert!(id == 0 || index.name(id).is_empty());
            assert!(held(&index) <= 2, "{} bytes of names held", held(&index));
        }
        assert_eq!(index.failure().unwrap(), refusal);
        let index = Index::open(&file).unwrap();
        let _ = query::tree(&index, &TreeQuery::default());
        assert_eq!(index.failure().unwrap(), refusal);
        let index = Index::open(&file).unwrap();
        let name = vec![0u8; length];
        let mut paged = index.files_named(0, 1001, &[&name]).unwrap();
        assert!(paged.next().is_none());
        assert_eq!(index.failure().unwrap(), refusal);
        fs::remove_file(&file).unwrap();
    }
}

/// A name below the root is read up to `NAME_BYTES`, 1 KiB, and refused
/// `index_corrupt` one byte past it, in every read that decodes one:
/// an entry read alone and in its block, a directory's and a
/// file's rows read a page at a time, the names `lookup` compares as a
/// case-insensitive volume does, `scan_errors`, and a directory's
/// subdirectories read without `dirs_parent_name`, through their nodes.
/// With the index, `subdirs_in` reads ids alone, and the name is refused
/// where it is read next. A name `lookup` is asked for past the bound names
/// no entry, and costs no query.
#[test]
#[allow(clippy::too_many_lines)] // each read, at both lengths
fn p5_sec_11_a_name_is_read_to_1_kib_and_refused_past_it() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for len in [1024usize, 1025] {
        let fits = len <= super::NAME_BYTES;
        let dir_name = vec![b'B'; len];
        let file_name = vec![b'F'; len];
        let at = |what: &str, sql: &str| {
            let file = layout(
                &dir.join(format!("{what}-{len}")),
                &format!("UPDATE scan_volumes SET case_sensitive = 0; {sql}"),
            );
            Index::open(&file).unwrap()
        };
        let dir_sql = format!(
            "UPDATE dirs SET name = x'{}' WHERE id = 3;",
            "42".repeat(len)
        );
        let file_sql = format!(
            "UPDATE files SET name = x'{}' WHERE id = 4;",
            "46".repeat(len)
        );
        let dir_refused = format!("dirs row 3: its name takes {len} bytes, more than 1024");
        let file_refused = format!("files row 4: its name takes {len} bytes, more than 1024");
        let expect = |index: &Index, refusal: &str, what: &str| {
            if fits {
                assert!(
                    index.failure().is_none(),
                    "{what} {len}: {:?}",
                    index.failure()
                );
            } else {
                assert_eq!(index.failure().as_deref(), Some(refusal), "{what} {len}");
            }
        };
        // Alone, then in its block (a walk from the entry before it).
        let index = at("dir", &dir_sql);
        assert_eq!(*index.name(3), *if fits { &dir_name[..] } else { b"" });
        expect(&index, &dir_refused, "alone");
        let index = at("dir", &dir_sql);
        let _ = index.name(2);
        assert_eq!(*index.name(3), *if fits { &dir_name[..] } else { b"" });
        assert!(fits || index.blocks.borrow().is_empty());
        expect(&index, &dir_refused, "block");
        let index = at("file", &file_sql);
        assert_eq!(*index.name(4), *if fits { &file_name[..] } else { b"" });
        expect(&index, &file_refused, "file alone");
        let index = at("file", &file_sql);
        let _ = index.name(3);
        assert_eq!(*index.name(4), *if fits { &file_name[..] } else { b"" });
        expect(&index, &file_refused, "file block");
        // A page at a time.
        let index = at("dir", &dir_sql);
        let names: Vec<Vec<u8>> = index.dirs_in(0, 5).map(|row| row.name).collect();
        assert_eq!(names.len(), if fits { 4 } else { 0 });
        expect(&index, &dir_refused, "dirs_in");
        let index = at("file", &file_sql);
        let found: Vec<u32> = index
            .files_named(0, 5, &[b"root.txt".as_slice(), &file_name])
            .unwrap()
            .map(|row| row.id)
            .collect();
        assert_eq!(found, if fits { vec![1, 4] } else { vec![] });
        expect(&index, &file_refused, "files_named");
        // Compared as the volume compares names: in another case.
        let lower = |name: &[u8]| name.to_ascii_lowercase();
        let index = at("dir", &dir_sql);
        let found = index.lookup([b"a".as_slice(), &lower(&dir_name)]);
        assert_eq!(found, fits.then_some(3));
        let index = at("dir", &dir_sql);
        assert_eq!(index.lookup([b"a".as_slice(), b"x"]), None);
        expect(&index, &dir_refused, "folded dirs");
        let index = at("file", &file_sql);
        let found = index.lookup([b"a".as_slice(), b"b", &lower(&file_name)]);
        assert_eq!(found, fits.then_some(4));
        let index = at("file", &file_sql);
        assert_eq!(index.lookup([b"a".as_slice(), b"b", b"x"]), None);
        expect(&index, &file_refused, "folded files");
        // A directory's subdirectories: ids alone through the index, then
        // their nodes without it.
        let index = at("dir", &dir_sql);
        assert_eq!(index.child_dirs(2), [(3, 4)]);
        assert!(index.failure().is_none());
        let index = at("dir", &format!("{dir_sql} DROP INDEX dirs_parent_name;"));
        let subdirs = index.child_dirs(2);
        assert_eq!(subdirs, if fits { vec![(3, 4)] } else { vec![] });
        expect(&index, &dir_refused, "subdirs_in");
        // An entry a directory listed but could not examine.
        let index = at(
            "error",
            &format!(
                "UPDATE dirs SET errors = 13 WHERE id = 5; \
                 INSERT INTO scan_errors VALUES (5, x'{}', 13);",
                "45".repeat(len)
            ),
        );
        match index.scan_errors() {
            Ok(rows) => {
                assert!(fits);
                assert!(rows.iter().any(
                    |(dir, name, _)| *dir == 5 && name.as_ref().is_some_and(|n| n.len() == len)
                ));
            }
            Err(CoreError::IndexCorrupt { message, .. }) => {
                assert!(!fits);
                assert_eq!(
                    message,
                    format!(
                        "scan_errors: a name directory 5 listed takes {len} bytes, more than 1024"
                    )
                );
            }
            Err(e) => panic!("{e:?}"),
        }
    }
    // Past the bound, a name asked for is no entry's, read or not.
    let index = Index::open(&layout(&dir.join("asked"), "")).unwrap();
    let long = vec![b'a'; 1025];
    let steps = index
        .budget
        .steps
        .load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(index.lookup([long.as_slice()]), None);
    assert!(index.failure().is_none());
    assert_eq!(
        index
            .budget
            .steps
            .load(std::sync::atomic::Ordering::Relaxed),
        steps
    );
}

/// `lookup` holds a directory `dirs_parent_name` finds to the name its
/// row bears: a file whose index maps `a`'s parent and name
/// to `c`'s row, every table row honest, answers that `/t/a` is no entry,
/// where it read `c` in its place; `c` is still found by its own name, and
/// an honest file finds both.
/// `dirs_parent_name` swapped for an index whose entry for `a` (row 2)
/// points at row 5, `c`, and which has no entry for either row.
const POINTS_A_AT_C: &str = "CREATE TABLE d2 (id INTEGER PRIMARY KEY, parent_id INTEGER, name BLOB); \
     INSERT INTO d2 SELECT id, parent_id, name FROM dirs WHERE id NOT IN (2, 5); \
     INSERT INTO d2 SELECT 5, parent_id, name FROM dirs WHERE id = 2; \
     CREATE INDEX d2_pn ON d2 (parent_id, name); \
     PRAGMA writable_schema = ON; \
     UPDATE sqlite_schema SET rootpage = \
       (SELECT rootpage FROM sqlite_schema WHERE name = 'd2_pn') \
       WHERE name = 'dirs_parent_name'; \
     DELETE FROM sqlite_schema WHERE name IN ('d2', 'd2_pn'); \
     PRAGMA writable_schema = RESET;";

#[test]
fn p5_sec_11_a_parent_index_pointing_at_another_row_finds_nothing() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let honest = Index::open(&layout(&dir.join("honest"), "")).unwrap();
    assert_eq!(honest.lookup([b"a".as_slice()]), Some(2));
    assert_eq!(honest.lookup([b"c".as_slice()]), Some(5));
    let file = layout(&dir.join("points"), POINTS_A_AT_C);
    let index = Index::open(&file).unwrap();
    assert!(index.parents_indexed);
    assert_eq!(index.lookup([b"a".as_slice()]), None);
    assert_eq!(index.lookup([b"a".as_slice(), b"b"]), None);
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

/// P5-SEC-11: an entry of `dirs_parent_name` is taken only from a
/// row whose parent is the directory looked in and whose id lies in its
/// subtree: `b` (row 3, in `a`) indexed in the root as well, and `c` (row 5)
/// whose row names `a` its parent though it lies after `a`'s subtree, are
/// found in neither.
#[test]
fn p5_sec_11_a_parent_index_entry_under_another_directory_finds_nothing() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let file = layout(
        &dir.join("root"),
        "CREATE TABLE d2 (id INTEGER PRIMARY KEY, parent_id INTEGER, name BLOB); \
         INSERT INTO d2 SELECT id, parent_id, name FROM dirs WHERE id != 3; \
         INSERT INTO d2 SELECT 3, 0, name FROM dirs WHERE id = 3; \
         CREATE INDEX d2_pn ON d2 (parent_id, name); \
         PRAGMA writable_schema = ON; \
         UPDATE sqlite_schema SET rootpage = \
           (SELECT rootpage FROM sqlite_schema WHERE name = 'd2_pn') \
           WHERE name = 'dirs_parent_name'; \
         DELETE FROM sqlite_schema WHERE name IN ('d2', 'd2_pn'); \
         PRAGMA writable_schema = RESET;",
    );
    let index = Index::open(&file).unwrap();
    assert!(index.parents_indexed);
    assert_eq!(index.lookup([b"b".as_slice()]), None);
    assert!(index.failure().is_none(), "{:?}", index.failure());
    let file = layout(
        &dir.join("after"),
        "UPDATE dirs SET parent_id = 2 WHERE id = 5",
    );
    let index = Index::open(&file).unwrap();
    assert!(index.parents_indexed);
    assert_eq!(index.lookup([b"a".as_slice(), b"c"]), None);
    assert_eq!(index.lookup([b"a".as_slice(), b"b"]), Some(3));
}

/// P5-SEC-11: the same index on a volume that compares names
/// without case. A name not found as written is looked for as the volume
/// compares names (`folded`), and there too the directory is taken from
/// its own row: `a`, in either case, finds nothing where the entry that
/// bears its name points at `c`, and `c` is found by its row's name.
#[test]
fn p5_sec_11_a_parent_index_pointing_at_another_row_finds_nothing_without_case() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let folding = |at: &Path, sql: &str| {
        let mut tree = MemProvider::new("/t");
        tree.compares_names(false, duscope_walk::Normalization::None)
            .file("root.txt", 10)
            .file("a/b/f", 8192)
            .dir("c");
        let file = small_index(at, &tree, "abcdef012345", 1);
        Connection::open(&file).unwrap().execute_batch(sql).unwrap();
        file
    };
    let honest = Index::open(&folding(&dir.join("honest"), "")).unwrap();
    assert_eq!(honest.lookup([b"A".as_slice()]), Some(2));
    assert_eq!(honest.lookup([b"A".as_slice(), b"B"]), Some(3));
    assert_eq!(honest.lookup([b"C".as_slice()]), Some(5));
    let index = Index::open(&folding(&dir.join("points"), POINTS_A_AT_C)).unwrap();
    assert!(index.parents_indexed);
    for asked in [b"a", b"A"] {
        assert_eq!(index.lookup([asked.as_slice()]), None);
        assert_eq!(index.lookup([asked.as_slice(), b"b"]), None);
    }
    for asked in [b"c", b"C"] {
        assert_eq!(index.lookup([asked.as_slice()]), Some(5));
    }
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

/// The root's row holds the root's whole path, up to `NAME_LENGTH`, 4 KiB
/// (`PATH_MAX` on Linux): a path of 4,096 bytes is read, alone, in its
/// block and a page at a time, and one of 4,097 is too long to read.
#[test]
fn p5_sec_11_a_root_path_of_4_kib_is_read() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for len in [4096usize, 4097] {
        let mut path = vec![b'/'];
        path.extend(vec![b'r'; len - 1]);
        let hex = format!("2f{}", "72".repeat(len - 1));
        let file = layout(
            &dir.join(format!("root-{len}")),
            &format!(
                "UPDATE dirs SET name = x'{hex}' WHERE id = 0; \
                 UPDATE scan_meta SET value = x'{hex}' WHERE key IN ('root', 'root_as_given');"
            ),
        );
        let index = Index::open(&file).unwrap();
        assert_eq!(index.root_path().as_os_str().len(), len);
        assert!(index.node(0).is_dir() == (len == 4096));
        let _ = index.name(1);
        let rows: Vec<u32> = index.dirs_in(0, 5).map(|row| row.id).collect();
        if len == 4096 {
            assert!(index.failure().is_none(), "{:?}", index.failure());
            assert_eq!(rows, [0, 2, 3, 5]);
            assert_eq!(*index.name(0), path[1..]);
        } else {
            assert_eq!(index.failure().as_deref(), Some("string or blob too big"));
        }
    }
}

/// An index is read with pages of 4 KiB or more, as every index is
/// written: at 512 bytes, which `SQLite` allows, a name of 1 KiB overflows
/// its page and rows can share a chain, so the file is refused at open,
/// before a row is read. 8 KiB pages open.
#[test]
fn p5_sec_11_a_page_size_below_4_kib_is_refused() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for (size, opens) in [
        (512, false),
        (1024, false),
        (2048, false),
        (4096, true),
        (8192, true),
    ] {
        let file = layout(
            &dir.join(format!("pages-{size}")),
            &format!("PRAGMA page_size = {size}; VACUUM;"),
        );
        let read: i64 = Connection::open(&file)
            .unwrap()
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .unwrap();
        assert_eq!(read, size);
        if opens {
            let index = Index::open(&file).unwrap();
            assert_eq!(index.lookup([b"a".as_slice(), b"b", b"f"]), Some(4));
        } else {
            assert_eq!(
                refused(&file),
                format!("its pages are {size} bytes, fewer than the 4096 an index is written with")
            );
        }
    }
}

/// A read that keeps every row it reads, the volumes and the errors
/// among them, holds no more bytes than the file holds: a file whose
/// `scan_volumes`, or `dirs`, pages lead back to one another, so that a
/// read meets each row 251,001 times, fails it on those bytes, long before
/// its step budget would have, where each row met was kept until then.
/// The same rows, read once, are kept whole.
#[test]
fn p5_sec_11_a_read_that_keeps_every_row_holds_no_more_than_the_file() {
    use std::sync::atomic::Ordering::Relaxed;
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let errors = "UPDATE dirs SET errors = 13; \
                  INSERT INTO scan_errors VALUES (2, x'6e616d65', 13);";
    let honest = Index::open(&layout(&dir.join("honest"), errors)).unwrap();
    assert_eq!(honest.volumes().len(), 1);
    assert_eq!(honest.scan_errors().unwrap().len(), 5);
    assert!(honest.failure().is_none(), "{:?}", honest.failure());
    let held = |index: &Index, table: &str, message: &str| {
        let bytes = index.budget.bytes.load(Relaxed);
        assert_eq!(
            message,
            format!("the rows read of {table} take more than the {bytes} bytes the file holds")
        );
        let (steps, limit) = (
            index.budget.steps.load(Relaxed),
            index.budget.limit.load(Relaxed),
        );
        assert!(steps < limit / 2, "{steps} steps of {limit}");
    };
    let volumes = layout(&dir.join("volumes"), "");
    page_loop(&volumes, "scan_volumes", 1);
    let index = Index::open(&volumes).unwrap();
    assert_eq!(index.volumes(), []);
    held(&index, "scan_volumes", &index.failure().unwrap());
    // Without `dirs_errors`, which the format allows, the errors are read
    // from `dirs` itself.
    let dirs = layout(
        &dir.join("dirs"),
        &format!("{errors} DROP INDEX dirs_errors;"),
    );
    page_loop(&dirs, "dirs", 1);
    let index = Index::open(&dirs).unwrap();
    match index.scan_errors() {
        Err(CoreError::IndexCorrupt { message, .. }) => {
            held(&index, "dirs and scan_errors", &message);
        }
        other => panic!("{other:?}"),
    }
}

/// Each text of a volume's row counts toward the bytes a read of the
/// volumes keeps, whatever the others hold: a row whose mount point, type,
/// reason or options alone holds 1,000 bytes, the others empty or NULL,
/// takes more than a file of 500 bytes holds, and the read keeps none and
/// fails; within 2,000 bytes, it keeps the row.
#[test]
fn p5_test_08b_every_text_of_a_volume_row_counts_toward_what_its_read_keeps() {
    use std::sync::atomic::Ordering::Relaxed;
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let long = "x".repeat(1000);
    for (column, value) in [
        ("mount_point", format!("CAST('{long}' AS BLOB)")),
        ("fs_type", format!("'{long}'")),
        ("reason", format!("'{long}'")),
        ("options", format!("'{long}'")),
    ] {
        let sql = format!(
            "UPDATE scan_volumes SET mount_point = x'', fs_type = '', reason = NULL, \
             options = NULL; UPDATE scan_volumes SET {column} = {value};"
        );
        let file = layout(&dir.join(column), &sql);
        let index = Index::open(&file).unwrap();
        index.budget.bytes.store(500, Relaxed);
        assert_eq!(index.volumes(), [], "{column}");
        assert!(index.failure().is_some(), "{column}");
        let index = Index::open(&file).unwrap();
        index.budget.bytes.store(2_000, Relaxed);
        assert_eq!(index.volumes().len(), 1, "{column}");
        assert_eq!(index.failure(), None, "{column}");
    }
}

/// A small index whose ids are known, under `dir`: `/t` holding `root.txt`
/// (1), `a` (2) holding `b` (3) holding `f` (4), and `c` (5); then changed
/// by `sql`, as whoever made a damaged or hostile file could.
fn layout(dir: &Path, sql: &str) -> PathBuf {
    let mut tree = MemProvider::new("/t");
    tree.file("root.txt", 10).file("a/b/f", 8192).dir("c");
    let file = small_index(dir, &tree, "abcdef012345", 1);
    let db = Connection::open(&file).unwrap();
    db.execute_batch(sql).unwrap();
    drop(db);
    file
}

/// Rows whose ids break the layout, each with the start of what the read
/// reports: a parent cycle (two directories, two files), an entry its own
/// parent, own files or a subtree that end before their directory or past
/// the scan's six entries, a parent after the entry, and a directory with
/// no parent below the root.
const OUT_OF_LAYOUT: [(&str, &str); 11] = [
    (
        "UPDATE dirs SET parent_id = 3 WHERE id = 2",
        "dirs row 2: its parent_id 3 is not below its id",
    ),
    (
        "UPDATE dirs SET parent_id = 2 WHERE id = 2",
        "dirs row 2: its parent_id 2 is not below its id",
    ),
    (
        "UPDATE dirs SET last_id = 1 WHERE id = 2",
        "dirs row 2: id <= files_end <= last_id < n_entries fails (files_end 2, last_id 1, \
         n_entries 6)",
    ),
    (
        "UPDATE dirs SET last_id = 6 WHERE id = 2",
        "dirs row 2: id <= files_end <= last_id < n_entries fails (files_end 2, last_id 6,",
    ),
    (
        "UPDATE dirs SET last_id = 6 WHERE id = 0",
        "dirs row 0: id <= files_end <= last_id < n_entries fails (files_end 1, last_id 6,",
    ),
    (
        "UPDATE dirs SET files_end = 2 WHERE id = 3",
        "dirs row 3: id <= files_end <= last_id < n_entries fails (files_end 2, last_id 4,",
    ),
    (
        "UPDATE dirs SET files_end = 5 WHERE id = 3",
        "dirs row 3: id <= files_end <= last_id < n_entries fails (files_end 5, last_id 4,",
    ),
    (
        "UPDATE files SET parent_id = 4 WHERE id = 1; UPDATE files SET parent_id = 1 WHERE id = 4",
        "files row 1: its parent_id 4 is not below its id",
    ),
    (
        "UPDATE files SET parent_id = 4 WHERE id = 4",
        "files row 4: its parent_id 4 is not below its id",
    ),
    (
        "UPDATE dirs SET parent_id = 5 WHERE id = 3",
        "dirs row 3: its parent_id 5 is not below its id",
    ),
    (
        "UPDATE dirs SET parent_id = NULL WHERE id = 3",
        "dirs row 3: its parent_id is NULL, which only the root's may be",
    ),
];

#[test]
fn p5_sec_04_rows_out_of_layout_fail_the_read_and_every_walk_ends() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    // The layout the rows below break.
    let sound = Index::open(&layout(&dir.join("sound"), "")).unwrap();
    let paths: Vec<Vec<u8>> = (0..sound.len()).map(|id| sound.path(id)).collect();
    assert_eq!(
        paths,
        [&b""[..], b"root.txt", b"a", b"a/b", b"a/b/f", b"c"],
        "the ids the cases name"
    );
    assert!(sound.failure().is_none());
    for (n, (sql, reported)) in OUT_OF_LAYOUT.into_iter().enumerate() {
        let index = Index::open(&layout(&dir.join(n.to_string()), sql)).unwrap();
        // Every climb to the root ends, and no directory is its own
        // subdirectory.
        for id in 0..index.len() {
            index.path(id);
            assert!(
                index.child_dirs(id).iter().all(|&(child, _)| child > id),
                "{sql}: {id}"
            );
        }
        // So does every query that walks the tree.
        query::top(
            &index,
            &TopQuery {
                files: true,
                ..TopQuery::default()
            },
        );
        query::top(&index, &TopQuery::default());
        query::tree(
            &index,
            &TreeQuery {
                depth: Some(10),
                ..TreeQuery::default()
            },
        );
        let failure = index.failure();
        assert!(
            failure.as_deref().is_some_and(|f| f.starts_with(reported)),
            "{sql}: {failure:?}"
        );
    }
}

#[test]
fn p5_sec_04_a_directory_naming_itself_its_parent_is_not_its_own_subdirectory() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let sound = Index::open(&layout(&dir.join("sound"), "")).unwrap();
    let deep = TreeQuery {
        depth: Some(10),
        ..TreeQuery::default()
    };
    // The root names itself its parent: a row the reader accepts, since the
    // root is its own parent, and its subdirectories are still `a` and `c`.
    let index = Index::open(&layout(
        &dir.join("root"),
        "UPDATE dirs SET parent_id = 0 WHERE id = 0",
    ))
    .unwrap();
    assert_eq!(index.child_dirs(0), [(2, 4), (5, 5)]);
    assert_eq!(index.child_dirs(0), sound.child_dirs(0));
    assert_eq!(
        json(query::tree(&index, &deep).entries),
        json(query::tree(&sound, &deep).entries)
    );
    assert!(index.failure().is_none());
    // A directory below it: not its own subdirectory, and refused when read.
    let index = Index::open(&layout(
        &dir.join("below"),
        "UPDATE dirs SET parent_id = 3 WHERE id = 3",
    ))
    .unwrap();
    assert!(index.child_dirs(3).is_empty());
    assert!(index.child_dirs(2).is_empty());
    index.node(3);
    assert!(
        index
            .failure()
            .is_some_and(|f| f.starts_with("dirs row 3: its parent_id 3 is not below its id")),
        "{:?}",
        index.failure()
    );
}

/// A view of a folder ([`Subtree`]), which `render`, `tree` and the viewer
/// read a path below the root through, keeps every id it gives inside the
/// folder, however the rows lie: `b`'s subtree ending past `a`'s, its last
/// id read as the view's past the view's end, was a class looked up past
/// the end of the treemap's list, a panic. Such a row is the index's
/// failed read.
#[test]
fn p5_sec_04_a_view_of_a_folder_keeps_its_ids_inside_it() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let index = Index::open(&layout(
        &dir.join("past"),
        "UPDATE dirs SET files_end = 5, last_id = 5 WHERE id = 3",
    ))
    .unwrap();
    let a = Subtree::new(&index, 2);
    assert_eq!(a.len(), 3);
    for id in 0..a.len() {
        let node = a.node(id);
        assert!(
            node.files_end < a.len() && node.last_id < a.len(),
            "{id}: {node:?}"
        );
    }
    assert!(
        index.failure().is_some_and(|f| f.starts_with(
            "dirs row 3: its parent_id 2 and last_id 5 put it outside the subtree of the entry 2, \
             which ends at 4"
        )),
        "{:?}",
        index.failure()
    );
    // A file whose parent lies before the folder.
    let index = Index::open(&layout(
        &dir.join("outside"),
        "UPDATE files SET parent_id = 0 WHERE id = 4",
    ))
    .unwrap();
    let a = Subtree::new(&index, 2);
    a.node(2);
    assert!(
        index.failure().is_some_and(|f| f.starts_with(
            "files row 4: its parent_id 0 and last_id 4 put it outside the subtree of the entry 2"
        )),
        "{:?}",
        index.failure()
    );
    // The unbroken index reads as it did.
    let index = Index::open(&layout(&dir.join("sound"), "")).unwrap();
    let a = Subtree::new(&index, 2);
    assert_eq!(
        (0..a.len())
            .map(|id| a.node(id).last_id)
            .collect::<Vec<_>>(),
        [2, 2, 2]
    );
    assert!(index.failure().is_none());
}

/// The rows an import writes keep the layout: the reference fixture tree
/// exported as ncdu's JSON, as gdu's and as a `.gpscan`, imported again and
/// saved as the `import` verb saves it, reads whole with no failed read.
#[test]
fn p5_sec_04_imported_indexes_keep_the_layout() {
    use crate::interchange::gpscan::{self, GpscanOpts};
    use crate::interchange::import::import;
    use crate::interchange::ncdu::{self, NcduOpts};
    use std::os::unix::ffi::OsStrExt;

    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let (_, _, _, scanned) = fixture_index(&dir.join("scan"), Attrs::Basic);
    let mut ncdu_json = Vec::new();
    let opts = NcduOpts {
        progver: "0.0.0",
        timestamp: 1,
    };
    ncdu::write(&scanned, 0, &opts, &mut ncdu_json).unwrap();
    let mut gdu_json = ncdu_json.clone();
    let at = gdu_json
        .windows(9)
        .position(|w| w == b"\"duscope\"")
        .unwrap();
    gdu_json.splice(at..at + 9, b"\"gdu\"".iter().copied());
    let mut gpscan_xml = Vec::new();
    let opts = GpscanOpts {
        apparent: false,
        volume_path: b"/".to_vec(),
        volume_size: 1 << 40,
        free_space: 1 << 39,
        scan_time_ns: 1,
        app_version: "0.0.0",
    };
    gpscan::write(&scanned, 0, &opts, &mut gpscan_xml).unwrap();
    for (name, bytes) in [
        ("ncdu", ncdu_json),
        ("gdu", gdu_json),
        ("gpscan", gpscan_xml),
    ] {
        let mut imported = import(bytes.as_slice(), None).unwrap();
        assert_eq!(imported.format.as_str(), name);
        let rollup = roll_up(&mut imported.arena);
        let root = PathBuf::from(std::ffi::OsStr::from_bytes(&imported.root));
        let mut meta = meta(ScanId::new(name.as_bytes(), 1, [0; 8]), &root, 1);
        meta.source = imported.format.source().to_owned();
        IndexWriter::write(&imported.arena, &rollup, &meta, &dir.join(name)).unwrap();
        let index = Index::open(&index_path(&dir.join(name), &meta.scan_id)).unwrap();
        assert!(index.len() > 100, "{name}: {} entries", index.len());
        for id in 0..index.len() {
            index.path(id);
            index.child_dirs(id);
            // As a walk down the tree holds a directory's children.
            let _ = query::children(&index, &index.node(id)).count();
        }
        assert!(index.failure().is_none(), "{name}: {:?}", index.failure());
        // As `scans --check` holds every row: dense ids, each nested where
        // its parent's ids place it.
        crate::check::rows_keep_the_layout(&index).unwrap();
    }
}

#[test]
fn p5_cli_02_a_directory_reads_the_device_it_lies_on() {
    // The root on device 1; `data` on device 2 through a firmlink, as
    // macOS's /Users is on the Data volume; `data/sub` and the file in it
    // there too.
    let entry = |name: &str, parent: u32, dir: Option<u32>, dev: u64, boundary| Entry {
        name: NameRef::from(name),
        parent: DirId::new(parent),
        dir: dir.map(DirId::new),
        kind: if dir.is_some() { Kind::Dir } else { Kind::File },
        apparent: 10,
        allocated: 4096,
        mtime_ns: 0,
        ctime_ns: 0,
        nlink: 1,
        dev,
        ino: u64::from(dir.unwrap_or(9)) + 1,
        mnt_id: dev,
        share: Share::None,
        boundary,
        flags: Flags::empty(),
        full: None,
    };
    let closed = |dir: u32| ScanEvent::DirClosed {
        dir: DirId::new(dir),
        errno: None,
    };
    let mut arena = Arena::new(Attrs::Basic);
    for event in [
        ScanEvent::Entry(entry("/t", 0, Some(0), 1, Boundary::None)),
        ScanEvent::Entry(entry("data", 0, Some(1), 2, Boundary::Firmlink)),
        ScanEvent::Entry(entry("top", 0, None, 1, Boundary::None)),
        closed(0),
        ScanEvent::Entry(entry("sub", 1, Some(2), 2, Boundary::None)),
        closed(1),
        ScanEvent::Entry(entry("f", 2, None, 2, Boundary::None)),
        closed(2),
    ] {
        arena.push(event).unwrap();
    }
    let rollup = roll_up(&mut arena);
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let id = ScanId::new(b"/t", 1, [0; 8]);
    IndexWriter::write(&arena, &rollup, &meta(id.clone(), Path::new("/t"), 1), &dir).unwrap();
    let index = Index::open(&index_path(&dir, &id)).unwrap();
    let devs: Vec<(Vec<u8>, Option<u64>)> = (0..index.len())
        .map(|id| (index.path(id), index.dir_dev(id)))
        .collect();
    assert_eq!(
        devs,
        [
            (b"".to_vec(), Some(1)),
            (b"top".to_vec(), None),
            (b"data".to_vec(), Some(2)),
            (b"data/sub".to_vec(), Some(2)),
            (b"data/sub/f".to_vec(), None),
        ]
    );
    assert_eq!(index.dir_dev(index.len()), None);
    assert_eq!(index.failure(), None);
}

// P2-QRY-10: the size index is not part of the format's contract.

/// The size index as a program writing within the format may leave it:
/// what the change is, the statements that make it from the index duscope
/// writes, and whether the queries can still name it.
const SIZE_INDEXES: [(&str, &str, bool); 10] = [
    ("dropped", "DROP INDEX files_allocated;", false),
    (
        "partial",
        "DROP INDEX files_allocated; \
         CREATE INDEX files_allocated ON files (allocated DESC) WHERE allocated > 0;",
        false,
    ),
    (
        "on-apparent",
        "DROP INDEX files_allocated; CREATE INDEX files_allocated ON files (apparent DESC);",
        false,
    ),
    (
        "an-expression",
        "DROP INDEX files_allocated; CREATE INDEX files_allocated ON files (allocated + 0 DESC);",
        false,
    ),
    (
        "allocated-second",
        "DROP INDEX files_allocated; CREATE INDEX files_allocated ON files (id, allocated DESC);",
        false,
    ),
    (
        "on-another-table",
        "DROP INDEX files_allocated; \
         CREATE INDEX files_allocated ON type_stats (allocated DESC);",
        false,
    ),
    (
        "unique",
        "DROP INDEX files_allocated; \
         CREATE UNIQUE INDEX files_allocated ON files (allocated DESC, id);",
        false,
    ),
    (
        "ascending",
        "DROP INDEX files_allocated; CREATE INDEX files_allocated ON files (allocated);",
        true,
    ),
    (
        "capitals-and-a-second-key",
        "DROP INDEX files_allocated; \
         CREATE INDEX FILES_ALLOCATED ON files (allocated DESC, apparent);",
        true,
    ),
    ("as-written", "", true),
];

/// A copy of the index file at `file`, beside it as `name`, changed by
/// `sql` through a connection that may write anything, and opened as a
/// saved scan.
fn changed_copy(file: &Path, name: &str, sql: &str) -> Index {
    let copy = file.with_file_name(format!("{name}.db"));
    fs::copy(file, &copy).unwrap();
    let db = Connection::open(&copy).unwrap();
    db.execute_batch(sql).unwrap();
    drop(db);
    Index::open(&copy).unwrap()
}

/// A size index counts when the queries can name it: `files_allocated` on
/// `files`, over the whole table, not unique, its first key `allocated` in
/// either direction. The walk's statement prepares on each that counts, and
/// fails on a file without one or with a partial one.
#[test]
fn p2_qry_10_a_size_index_counts_where_the_queries_can_name_it() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("a/x", 10).file("a/y", 20).file("b/z", 20);
    let file = small_index(&env.tmp_dir(), &tree, "abcdef012345", 1);
    let walk = "SELECT id FROM files INDEXED BY files_allocated \
                WHERE id BETWEEN 0 AND 9 ORDER BY allocated DESC, id";
    for (name, sql, usable) in SIZE_INDEXES {
        let copy = changed_copy(&file, name, sql);
        assert_eq!(copy.size_index(), usable, "{name}");
        let prepared = copy.db().prepare(walk).map(drop);
        if usable {
            prepared.unwrap();
        } else if matches!(name, "dropped" | "partial" | "on-another-table") {
            assert!(prepared.is_err(), "{name}");
        }
        assert!(copy.failure().is_none(), "{name}");
    }
}

/// On a file whose size index the queries cannot name, every list query
/// answers as on the file duscope wrote, at the root and in subtrees: the
/// same rows, in the same order, and nothing fails. So does a file whose
/// size index runs the other way. The scan has every attribute, so that
/// `stale` reads access times and `by-type` modes.
#[test]
fn p2_qry_10_every_query_answers_alike_without_the_size_index() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let (_arena, _rollup, _root, index) = fixture_index(&dir, Attrs::Full);
    let subtrees: Vec<u32> = index
        .child_dirs(0)
        .into_iter()
        .take(2)
        .map(|(d, _)| d)
        .collect();
    let want = answers(&index, true);
    let want_under: Vec<_> = subtrees
        .iter()
        .map(|&d| answers(&Subtree::new(&index, d), true))
        .collect();
    for (name, sql, usable) in SIZE_INDEXES {
        if !matches!(name, "dropped" | "partial" | "ascending") {
            continue;
        }
        let copy = changed_copy(index.file(), name, sql);
        // Compared whole, not printed: the lists are long.
        assert!(answers(&copy, true) == want, "{name}");
        for (&d, want) in subtrees.iter().zip(&want_under) {
            assert!(
                answers(&Subtree::new(&copy, d), true) == *want,
                "{name} under {d}"
            );
        }
        assert!(copy.failure().is_none(), "{name}: {:?}", copy.failure());
        assert_eq!(copy.size_index(), usable, "{name}");
    }
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

// P5-SEC-11: a directory's subdirectories, read in time linear in
// them with `dirs_parent_name` or without it, and no statistics.

/// `dirs_parent_name` as a program writing within the format may leave it:
/// what the change is, the statements that make it from the index duscope
/// writes, and whether a search reads it.
const PARENT_INDEXES: [(&str, &str, bool); 11] = [
    ("dropped", "DROP INDEX dirs_parent_name;", false),
    (
        "on-name",
        "DROP INDEX dirs_parent_name; CREATE INDEX dirs_parent_name ON dirs (name);",
        false,
    ),
    (
        "parent-second",
        "DROP INDEX dirs_parent_name; CREATE INDEX dirs_parent_name ON dirs (name, parent_id);",
        false,
    ),
    (
        "an-expression",
        "DROP INDEX dirs_parent_name; CREATE INDEX dirs_parent_name ON dirs (parent_id + 0);",
        false,
    ),
    (
        "another-collation",
        "DROP INDEX dirs_parent_name; \
         CREATE INDEX dirs_parent_name ON dirs (parent_id COLLATE NOCASE, name);",
        false,
    ),
    (
        "a-column-in-another-collation",
        "DROP INDEX dirs_parent_name; \
         CREATE INDEX dirs_parent_name ON dirs (parent_id COLLATE BINARY, name); \
         PRAGMA writable_schema = ON; \
         UPDATE sqlite_schema SET sql = replace(sql, 'parent_id         INTEGER,', \
         'parent_id INTEGER COLLATE NOCASE,') WHERE name = 'dirs'; \
         PRAGMA writable_schema = OFF;",
        false,
    ),
    (
        "a-column-and-its-index-in-another-collation",
        "PRAGMA writable_schema = ON; \
         UPDATE sqlite_schema SET sql = replace(sql, 'parent_id         INTEGER,', \
         'parent_id INTEGER COLLATE NOCASE,') WHERE name = 'dirs'; \
         PRAGMA writable_schema = OFF;",
        true,
    ),
    (
        "partial",
        "DROP INDEX dirs_parent_name; \
         CREATE INDEX dirs_parent_name ON dirs (parent_id, name) WHERE depth > 0;",
        false,
    ),
    (
        "on-another-table",
        "DROP INDEX dirs_parent_name; CREATE INDEX dirs_parent_name ON files (parent_id, name);",
        false,
    ),
    (
        "capitals-without-the-name",
        "DROP INDEX dirs_parent_name; CREATE INDEX DIRS_PARENT_NAME ON dirs (parent_id DESC);",
        true,
    ),
    ("as-written", "", true),
];

/// Whether a search reads `dirs_parent_name` is `SQLite`'s own plan of the
/// statement that names it, so an index of that name that a search would
/// not read (another first key, an expression, a collation that is not
/// the column's, a partial one) is not named, and every read answers as on
/// the file duscope wrote: each directory's subdirectories, each path
/// looked up, and every list query.
#[test]
fn p5_sec_11_a_parent_index_counts_where_a_search_reads_it() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    // A wide directory of equal files, so that the last row `top --files`
    // keeps ties with others and the ties are walked in path order.
    for i in 0..40 {
        tree.file(format!("wide/d{i:02}/f"), 4096);
    }
    tree.file("a/b/c/d/e/f", 1 << 20)
        .file("a/x", 5)
        .dir("a/empty")
        .file("a-b/y", 4096)
        .file("z", 1);
    let file = small_index(&env.tmp_dir(), &tree, "abcdef012345", 1);
    let index = Index::open(&file).unwrap();
    assert!(index.parents_indexed);
    let ties = TopQuery {
        files: true,
        limit: Some(5),
        ..TopQuery::default()
    };
    let expected = (
        answers(&index, false),
        json(query::top(&index, &ties).entries),
    );
    for (name, sql, usable) in PARENT_INDEXES {
        let copy = changed_copy(&file, name, sql);
        assert_eq!(copy.parents_indexed, usable, "{name}");
        for id in 0..index.len() {
            assert_eq!(copy.child_dirs(id), index.child_dirs(id), "{name}: {id}");
            let path = index.path(id);
            let rel = path.split(|&b| b == b'/').filter(|c| !c.is_empty());
            assert_eq!(copy.lookup(rel), Some(id), "{name}: {id}");
        }
        assert_eq!(copy.lookup([&b"wide"[..], b"d99"]), None, "{name}");
        let answered = (
            answers(&copy, false),
            json(query::top(&copy, &ties).entries),
        );
        assert_eq!(answered, expected, "{name}");
        assert!(copy.failure().is_none(), "{name}: {:?}", copy.failure());
    }
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

/// A `dirs_parent_name` whose first key is `id` plans as a search of
/// `dirs` through it on `id` alone (`id>?`): the plan starts as a search
/// through the index does, but no `parent_id` narrows it, so each
/// directory a walk entered would read every directory after it. It is not
/// counted a parent index, and every read answers as on the file duscope
/// wrote.
#[test]
fn p5_test_08b_a_parent_index_searched_on_id_alone_is_not_counted() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    for i in 0..40 {
        tree.file(format!("wide/d{i:02}/f"), 4096);
    }
    tree.file("a/b/c/d/e/f", 1 << 20)
        .file("a/x", 5)
        .dir("a/empty")
        .file("z", 1);
    let file = small_index(&env.tmp_dir(), &tree, "abcdef012345", 1);
    let index = Index::open(&file).unwrap();
    assert!(index.parents_indexed);
    let expected = answers(&index, false);
    for (name, columns) in [("on-id", "id"), ("on-id-then-parent", "id, parent_id")] {
        let sql = format!(
            "DROP INDEX dirs_parent_name; CREATE INDEX dirs_parent_name ON dirs ({columns});"
        );
        let copy = changed_copy(&file, name, &sql);
        let plan: String = copy
            .db()
            .query_row(
                &format!("EXPLAIN QUERY PLAN {}", super::CHILD_DIRS),
                [0],
                |row| row.get(3),
            )
            .unwrap();
        assert!(
            plan.to_ascii_lowercase()
                .starts_with("search dirs using index dirs_parent_name (id>?)"),
            "{name}: {plan}"
        );
        assert!(!copy.parents_indexed, "{name}");
        for id in 0..index.len() {
            assert_eq!(copy.child_dirs(id), index.child_dirs(id), "{name}: {id}");
        }
        assert_eq!(answers(&copy, false), expected, "{name}");
        assert!(copy.failure().is_none(), "{name}: {:?}", copy.failure());
    }
}

/// `dirs_parent_name` is read as `SQLite` finds it, not checked against the
/// table, so one that lists a directory in a second parent as well (its
/// pages those of another table's, as a hostile file can make them) must
/// not make a walk down the tree enter that subtree twice, which, repeated
/// at each level, would cost twice as much for each: a directory's
/// subdirectories through it of which one lies outside its ids (`c/d` in
/// `a`), or inside the subtree of the one before (`c/d` in the root, after
/// `c`), are read from sibling to sibling instead, and answer as the file's
/// rows do.
#[test]
fn p5_sec_11_a_parent_index_listing_a_directory_twice_is_not_followed() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("a/x", 10).file("a/b/f", 20).file("c/d/g", 30);
    let file = small_index(&env.tmp_dir(), &tree, "abcdef012345", 1);
    let sound = Index::open(&file).unwrap();
    let a = sound.lookup([&b"a"[..]]).unwrap();
    let d = sound.lookup([&b"c"[..], b"d"]).unwrap();
    let lying = changed_copy(
        &file,
        "lying",
        &format!(
            "CREATE TABLE fake (parent_id, name, id, PRIMARY KEY (parent_id, name, id)) \
             WITHOUT ROWID; \
             INSERT INTO fake SELECT parent_id, name, id FROM dirs WHERE parent_id IS NOT NULL; \
             INSERT INTO fake VALUES ({a}, CAST('d' AS BLOB), {d}), (0, CAST('d' AS BLOB), {d}); \
             PRAGMA writable_schema = ON; \
             UPDATE sqlite_schema SET rootpage = \
             (SELECT rootpage FROM sqlite_schema WHERE name = 'fake') \
             WHERE name = 'dirs_parent_name'; \
             DELETE FROM sqlite_schema WHERE name = 'fake'; \
             PRAGMA writable_schema = OFF;"
        ),
    );
    assert!(lying.parents_indexed);
    for parent in [a, 0] {
        let listed: Vec<u32> = lying
            .db
            .prepare(super::CHILD_DIRS)
            .unwrap()
            .query_map([parent], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            listed.contains(&d),
            "the index lists c/d in {parent}: {listed:?}"
        );
    }
    for id in 0..sound.len() {
        assert_eq!(lying.child_dirs(id), sound.child_dirs(id), "{id}");
    }
    assert_eq!(answers(&lying, false), answers(&sound, false));
    assert!(lying.failure().is_none(), "{:?}", lying.failure());
}

/// A saved scan that is a chain of `d` directories, each the only one in
/// the one before, with no file, in the writer's layout,
/// then changed by `sql`.
fn chain(dir: &Path, d: u32, sql: &str) -> PathBuf {
    let mut tree = MemProvider::new("/t");
    tree.dir("x");
    let file = small_index(dir, &tree, "abcdef012345", 1);
    let db = Connection::open(&file).unwrap();
    db.execute_batch(&format!(
        "DELETE FROM files; DELETE FROM type_stats; \
         CREATE TEMP TABLE r AS SELECT * FROM dirs WHERE id = 0; \
         DELETE FROM dirs; \
         WITH RECURSIVE k(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM k WHERE i < {d} - 1) \
         INSERT INTO dirs (id, last_id, files_end, parent_id, depth, name, apparent, allocated, \
         cum_apparent, cum_allocated, cum_du_compatible, n_files, n_dirs, mtime, ctime, \
         max_mtime, dev, flags, errors) \
         SELECT i, {d} - 1, i, CASE WHEN i = 0 THEN NULL ELSE i - 1 END, i, \
         CASE WHEN i = 0 THEN (SELECT name FROM r) ELSE CAST('d' || i AS BLOB) END, \
         0, 0, 0, ({d} - i) * 4096, ({d} - i) * 4096, 0, {d} - 1 - i, 0, 0, 0, \
         (SELECT dev FROM r), 0, NULL FROM k; \
         UPDATE scan_meta SET value = {d} WHERE key = 'n_entries'; \
         {sql} VACUUM;"
    ))
    .unwrap();
    drop(db);
    file
}

/// The steps a walk down a chain may take for each directory, as the
/// budget counts them: about 38 with the index and 24 without it (1,000
/// and 4,000 directories, debug and release alike), where a read of the
/// rest of `dirs` for each directory takes thousands at these sizes, more
/// as the chain grows.
const CHAIN_STEPS: u64 = 256;

/// A chain without `dirs_parent_name`, which the format allows, is
/// read in steps linear in its directories, as with the index: `top` and
/// `tree` to its end, and the path of its last directory looked up, at two
/// sizes. Its steps are those the budget counts, every [`BUDGET_STEPS`]
/// steps of one step call: the reads of a walk from sibling to sibling are
/// short, while one that reads the rest of `dirs` is counted in full.
///
/// [`BUDGET_STEPS`]: super::BUDGET_STEPS
#[test]
fn p5_sec_11_a_chain_without_the_parent_index_is_read_in_linear_steps() {
    use std::sync::atomic::Ordering::Relaxed;
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for d in [1_000u32, 4_000] {
        let mut read = Vec::new();
        for (name, sql) in [("indexed", ""), ("noindex", "DROP INDEX dirs_parent_name;")] {
            let file = chain(&dir.join(format!("{name}-{d}")), d, sql);
            let index = Index::open(&file).unwrap();
            assert_eq!(index.parents_indexed, name == "indexed");
            let before = index.budget.steps.load(Relaxed);
            let top = query::top(
                &index,
                &TopQuery {
                    depth: Some(d),
                    ..TopQuery::default()
                },
            );
            let tree = query::tree(
                &index,
                &TreeQuery {
                    depth: Some(d),
                    ..TreeQuery::default()
                },
            );
            let names: Vec<Vec<u8>> = (1..d).map(|i| format!("d{i}").into_bytes()).collect();
            let found = index.lookup(names.iter().map(Vec::as_slice));
            let steps = index.budget.steps.load(Relaxed) - before;
            assert!(
                steps <= u64::from(d) * CHAIN_STEPS,
                "{name}, {d} directories: {steps} steps"
            );
            assert_eq!(found, Some(d - 1), "{name}, {d}");
            assert!(index.failure().is_none(), "{name}: {:?}", index.failure());
            read.push((json(top.entries), json(tree.entries)));
            fs::remove_file(&file).unwrap();
        }
        assert_eq!(read[0], read[1], "{d}");
    }
}

/// A file carrying `SQLite`'s statistics, which only `ANALYZE` writes and
/// which move the planner off `dirs_parent_name` (one
/// `sqlite_stat1` row on a chain), is refused, by name
/// and as the latest scan.
#[test]
fn p5_sec_11_statistics_are_refused() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let file = chain(
        &dir.join("stat1"),
        1_000,
        "ANALYZE; DELETE FROM sqlite_stat1; \
         INSERT INTO sqlite_stat1 VALUES ('dirs', 'dirs_parent_name', '1000 1000 1');",
    );
    refused_everywhere(
        &file,
        "its schema has sqlite_stat1, which duscope never writes",
    );
    let file = hostile(&dir, "analyzed", "ANALYZE;");
    let message = refused(&file);
    assert!(
        message.starts_with("its schema has sqlite_stat") && message.ends_with("never writes"),
        "{message}"
    );
}

/// A test's figures for what a file holds on disk ([`super::OnDisk`]):
/// its blocks, in 512-byte units, and the data it holds, `None` where the
/// filesystem cannot tell; and what the data were asked to, if they were.
pub(crate) struct Figures {
    blocks: u64,
    data: Option<u64>,
    asked: std::cell::Cell<Option<u64>>,
}

impl Figures {
    pub(crate) fn new(blocks: u64, data: Option<u64>) -> Figures {
        Figures {
            blocks,
            data,
            asked: std::cell::Cell::new(None),
        }
    }
}

impl super::OnDisk for Figures {
    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn data(&self, enough: u64) -> Option<u64> {
        self.asked.set(Some(enough));
        self.data.map(|data| data.min(enough))
    }
}

/// The budget's pages, pinned on the figures of the bench tree T2's
/// index (22,472 pages of 4 KiB, 179,776 blocks of 512 bytes on APFS): the
/// page count where the blocks hold at least an eighth of it, as an
/// honest file's do on disk and compressed the 2 to 3.6 times
/// measured, the data then not asked; where they hold less, the data the
/// file holds are asked, to its claimed length, and the larger of the two
/// taken, so an honest file the filesystem has not counted yet (one block,
/// as `OpenZFS` reports a file whose writes have not synced) or compresses
/// past 8 times reads in full, while a sparse file's few blocks earn 8
/// pages each, and its data no more than they hold. Data that fill less
/// than half the claim, as a sparse file's, are refused at open (a
/// seek's copy of a cell overflowing into the claim). A filesystem that
/// cannot tell leaves the page count, under the ceiling, or, where it
/// counts blocks but reports no data (APFS's decmpfs), the blocks' pages.
#[test]
fn p5_sec_11_the_budget_is_drawn_from_the_blocks_then_the_data() {
    use super::budget_pages;
    let (claimed, size, blocks) = (22_472u64, 4096u64, 179_776u64);
    let whole = claimed * size;
    let refused = |held: u64| {
        Err(format!(
            "it claims {claimed} pages of 4096 bytes, but the data it holds fill {held}, fewer \
             than half: a scan's file holds every page it claims"
        ))
    };
    let half = claimed / 2;
    let cases = [
        // What the file holds, the pages read, whether the data were asked.
        ("honest", Figures::new(blocks, None), Ok(claimed), false),
        (
            "compressed 3.6 times",
            Figures::new(blocks * 10 / 36, None),
            Ok(claimed),
            false,
        ),
        (
            "compressed 8 times",
            Figures::new(blocks / 8, None),
            Ok(claimed),
            false,
        ),
        (
            "compressed 9 times",
            Figures::new(blocks / 9, Some(whole)),
            Ok(claimed),
            true,
        ),
        (
            "not counted yet",
            Figures::new(1, Some(whole)),
            Ok(claimed),
            true,
        ),
        (
            "not counted, no data known",
            Figures::new(1, None),
            Ok(claimed),
            true,
        ),
        (
            "no blocks counted",
            Figures::new(0, Some(0)),
            Ok(claimed),
            false,
        ),
        // Blocks, but no data reported: a decmpfs file, whose map the
        // filesystem does not give. The blocks' pages, 8 each.
        (
            "compressed by decmpfs",
            Figures::new(blocks / 9, Some(0)),
            Ok((blocks / 9 * 512).div_ceil(size) * 8),
            true,
        ),
        // Half the claim held: the data's pages.
        (
            "half held",
            Figures::new(8, Some(half * size)),
            Ok(half),
            true,
        ),
        // A sparse file: 100 KiB of blocks and data, 25 pages, refused.
        (
            "sparse",
            Figures::new(200, Some(100 << 10)),
            refused(25),
            true,
        ),
        // Blocks that would earn more than half, as a file the filesystem
        // has kept blocks for past its data may have: the data decide, and
        // the message names them.
        (
            "blocks over half, data under it",
            Figures::new(12_000, Some(1_500 * size)),
            refused(1_500),
            true,
        ),
        // Its data more than its blocks, as a filesystem that compresses
        // what was written may report: still under half.
        (
            "sparse, compressed",
            Figures::new(8, Some(400 << 10)),
            refused(100),
            true,
        ),
        (
            "a page short of half",
            Figures::new(8, Some((half - 1) * size)),
            refused(half - 1),
            true,
        ),
    ];
    for (case, figures, pages, asked) in cases {
        assert_eq!(budget_pages(claimed, size, &figures), pages, "{case}");
        assert_eq!(
            figures.asked.get(),
            asked.then_some(whole),
            "{case}: the data asked"
        );
    }
    // The factor: 8, from the ratios above, for each page the blocks hold.
    assert_eq!(super::COMPRESSION, 8);
    assert_eq!(
        budget_pages(1 << 28, size, &Figures::new(8, Some(0))),
        Ok(8)
    );
    assert_eq!(super::HELD_SHARE, 2);
}

/// An honest index that the filesystem has not counted yet (one block,
/// as `OpenZFS` reports a file until its writes sync, about 5 s after a
/// save) is read in full: its data are the whole file, so `summary` and
/// `scans --check` (`PRAGMA quick_check`, then the sweep) answer as they
/// do on the file's own figures, where an earlier budget of 8 pages stopped
/// `quick_check` past 2^20 steps. Data of one page, as a sparse file's,
/// are refused at open. Blocks with no data reported, as decmpfs gives,
/// keep the cut to 8 pages a block, which stops it, and the refusal says
/// the pages it holds on disk were the limit; both errors carry the cut as
/// a typed fact (`budget_cut`), which the hint reads.
#[test]
fn p5_sec_11_a_file_whose_blocks_are_not_counted_yet_reads_in_full() {
    use std::sync::atomic::Ordering::Relaxed;
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    for d in 0..200u64 {
        for f in 0..250u64 {
            tree.file(format!("d{d}/f{f}.txt"), d * 250 + f);
        }
    }
    let file = small_index(&env.tmp_dir(), &tree, "000000000001", 0);
    let length = fs::metadata(&file).unwrap().len();
    let answers = |index: &Index| {
        let summary = query::summary(index, &[]);
        let problems = index.quick_check().unwrap();
        let swept = crate::check::sweep(index, &[]).unwrap();
        assert!(index.failure().is_none(), "{:?}", index.failure());
        (
            summary,
            problems,
            swept.dir_count,
            swept.changed_count,
            swept.first_changed,
        )
    };
    let own = answers(&Index::open(&file).unwrap());
    assert!(own.1.is_empty(), "{:?}", own.1);
    assert_eq!(own.2, 201);
    let fresh = Figures::new(1, Some(length));
    let index = Index::open_on(&file, Some(&fresh)).unwrap();
    assert_eq!(answers(&index), own);
    assert!(
        index.budget.steps.load(Relaxed) > 1 << 20,
        "past the earlier budget of 8 pages"
    );
    let sparse = Figures::new(1, Some(4096));
    let pages = length / 4096;
    match Index::open_on(&file, Some(&sparse)) {
        Err(CoreError::IndexCorrupt {
            message,
            budget_cut,
            ..
        }) => {
            assert_eq!(
                message,
                format!(
                    "it claims {pages} pages of 4096 bytes, but the data it holds fill 1, \
                     fewer than half: a scan's file holds every page it claims"
                )
            );
            assert!(budget_cut);
        }
        other => panic!("{other:?}"),
    }
    let unmapped = Figures::new(1, Some(0));
    let index = Index::open_on(&file, Some(&unmapped)).unwrap();
    assert_eq!(index.budget.limit.load(Relaxed), 1 << 20);
    assert!(!index.budget_cut(), "not before a read meets the cut");
    let refused = match index.quick_check() {
        Err(CoreError::IndexCorrupt {
            message,
            budget_cut,
            ..
        }) => {
            assert!(budget_cut);
            message
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(
        refused,
        format!(
            "a read ran past 1048576 steps, more than a file holding 8 pages needs: it claims \
             {pages} pages, but its blocks on disk and the data it holds give 8"
        )
    );
    assert!(index.budget_cut());
}

/// A file that holds what it claims earns 65,536 steps a page, but no read
/// takes more than the ceiling, 2^35 steps: the page loop
/// of [`page_loop`] claiming 1 TiB, 2^28 pages, with the blocks and data
/// of a file that holds them all, as a dense file on disk would, earns the
/// ceiling and not 2^44. A read stopped there says the ceiling was the
/// limit; the hint is the one for a damaged file, since no scan comes near
/// it (`budget_cut` false).
/// The ceiling itself is minutes of steps: the read here starts with the
/// budget spent, as one that reached it leaves it, and so stops at the
/// first count.
#[test]
fn p5_sec_11_a_file_claiming_past_the_ceiling_is_refused_at_it() {
    use std::sync::atomic::Ordering::Relaxed;
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&env.tmp_dir(), &tree, "000000000001", 0);
    page_loop(&file, "files", 2);
    claim(&file, 1 << 40);
    let dense = Figures::new(1 << 31, Some(1 << 40));
    let index = Index::open_on(&file, Some(&dense)).unwrap();
    assert_eq!(index.budget.pages.load(Relaxed), 1 << 28);
    assert_eq!(index.budget.limit.load(Relaxed), 1 << 35);
    index.budget.spent.store(true, Relaxed);
    // `tree` reads the files in full: past the counting's first call.
    let _ = query::tree(&index, &TreeQuery::default());
    let refused = index.failure().unwrap();
    assert_eq!(
        refused,
        "a read ran past 34359738368 steps, the most a read may take, whatever the file"
    );
    assert!(!index.budget_cut());
    fs::remove_file(&file).unwrap();
}

/// The caches of entries hold their names to a byte cap as well as a count:
/// the blocks kept, 32 at most, no more than 16 MiB of
/// names together, those used least lately dropped first; the entries read
/// one at a time, 16,384 at most, no more than 16 MiB, the set dropped
/// before one more would pass either. Names held to 1 KiB fill neither cap
/// before its count, but the root's of 4 KiB and 16,383 of 1 KiB pass the
/// singles' bytes: the caps hold whatever the names.
#[test]
fn p5_sec_11_a_cache_is_held_to_its_byte_cap() {
    use super::{BLOCKS, BLOCKS_BYTES, SINGLES, SINGLES_BYTES, blocks_kept, singles_keep};
    let mib = |n: usize| u32::try_from(n << 20).unwrap();
    let caps = super::Caps::default();
    let (blocks_cap, singles_cap) = (caps.blocks_bytes, caps.singles_bytes);
    // By count: 31 beside the one read.
    assert_eq!(blocks_kept(1, [1; 40], blocks_cap), BLOCKS - 1);
    // By bytes: 4 MiB read and 4 MiB each kept, 16 MiB in all.
    assert_eq!(blocks_kept(mib(4), [mib(4); 31], blocks_cap), 3);
    assert_eq!(
        blocks_kept(mib(4), [mib(1), mib(12), mib(1)], blocks_cap),
        1
    );
    assert_eq!(blocks_kept(mib(16), [1; 31], blocks_cap), 0);
    assert_eq!(BLOCKS_BYTES, 16 << 20);
    assert_eq!(blocks_cap, BLOCKS_BYTES);
    // The singles: the 16,384th fits, the 16,385th drops the set.
    assert!(singles_keep(SINGLES - 1, 0, 1, singles_cap));
    assert!(!singles_keep(SINGLES, 0, 1, singles_cap));
    // By bytes: one more past 16 MiB drops the set.
    assert!(singles_keep(1, SINGLES_BYTES - 1024, 1024, singles_cap));
    assert!(!singles_keep(1, SINGLES_BYTES - 1023, 1024, singles_cap));
    let held = 4096 + (SINGLES - 2) * 1024;
    assert!(
        !singles_keep(SINGLES - 1, held, 1024, singles_cap),
        "{held} bytes held"
    );
    assert_eq!(SINGLES_BYTES, 16 << 20);
    assert_eq!(singles_cap, SINGLES_BYTES);
}

/// P5-SEC-11: the caps held where entries are read, through
/// `read_block` and `read_one`, on a scan whose names are 1 KiB. Names held
/// to 1 KiB meet neither cap before its count (32 blocks of 256 KiB are
/// 8 MiB), so the test lowers them: blocks of 1 MiB in all, four of the
/// scan's, and entries read one at a time of 64 KiB, 64 names. A walk of
/// every entry keeps four blocks, not the 16 it reads, and 100 entries read
/// apart keep no more than 64; each cache's names stay within its cap.
#[test]
fn p5_sec_11_the_caches_are_held_to_their_byte_caps_where_entries_are_read() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    for f in 0..4000u32 {
        let name = format!("{f:04}{}", "n".repeat(1020));
        tree.file(format!("d{}/{name}", f / 500), 1);
    }
    let file = small_index(&env.tmp_dir(), &tree, "000000000001", 0);
    let opening = super::Opening {
        caps: super::Caps {
            blocks_bytes: 1 << 20,
            singles_bytes: 64 << 10,
        },
        ..super::Opening::default()
    };
    let index = Index::opened(&file, None, &opening).unwrap();
    let len = index.len();
    assert!(len > 4000);
    // Entries read apart: none beside the one before, no more than seven
    // of a block, so each is read alone.
    for id in (0..len).step_by(37).take(100) {
        assert!(!index.name(id).is_empty() || id == 0);
        let held: usize = index
            .singles
            .borrow()
            .values()
            .map(|(_, name)| name.len())
            .sum();
        assert!(held <= 64 << 10, "{held} bytes of entries read alone");
        assert_eq!(held, index.singles_bytes.get());
    }
    assert!(index.blocks.borrow().is_empty(), "every entry read alone");
    assert!(index.singles.borrow().len() <= 64);
    // A walk reads each block whole.
    let mut most = 0;
    for id in 0..len {
        let _ = index.name(id);
        let blocks = index.blocks.borrow();
        let held: u32 = blocks.iter().map(|block| block.bytes).sum();
        assert!(held <= 1 << 20, "{held} bytes in {} blocks", blocks.len());
        most = most.max(blocks.len());
    }
    assert_eq!(most, 4);
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

/// Runs `f` on a thread and waits `limit` for it: an open that waited for
/// ever would hold the test with it.
fn within<T: Send + 'static>(
    limit: std::time::Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sent.send(f());
    });
    received
        .recv_timeout(limit)
        .unwrap_or_else(|e| panic!("still waiting after {limit:?}: {e}"))
}

/// Makes a FIFO at `path`.
fn mkfifo(env: &TestEnv, path: &Path) {
    let made = env.command("mkfifo").arg(path).status().unwrap();
    assert!(made.success(), "mkfifo {}", path.display());
}

/// A FIFO at a saved scan's path, with a writer blocked opening it, is
/// refused at once and unopened: the open checks the
/// path before opening it, opens it without waiting, and checks it again
/// through the descriptor, so neither it nor `SQLite` waits for a writer,
/// and the writer never sees a reader come.
#[test]
fn p5_sec_11_a_fifo_at_the_path_is_refused_at_once() {
    use std::sync::mpsc;
    use std::time::Duration;
    let env = TestEnv::new();
    let fifo = env.tmp_dir().join("000000000001.db");
    mkfifo(&env, &fifo);
    let (tx, woke) = mpsc::channel();
    let writer = {
        let fifo = fifo.clone();
        std::thread::spawn(move || {
            let _open = fs::OpenOptions::new().write(true).open(&fifo);
            let _ = tx.send(());
        })
    };
    std::thread::sleep(Duration::from_millis(100));
    let at = fifo.clone();
    let started = std::time::Instant::now();
    let opened = within(Duration::from_secs(5), move || Index::open(&at).map(|_| ()));
    match opened {
        Err(CoreError::IndexCorrupt { message, .. }) => {
            assert_eq!(message, "it is not a saved scan's file: not a regular file");
        }
        other => panic!("{other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(
        woke.recv_timeout(Duration::from_millis(200)).is_err(),
        "the FIFO was opened"
    );
    // A link to a saved scan is refused too, not followed.
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&env.tmp_dir().join("real"), &tree, "000000000002", 0);
    let link = env.tmp_dir().join("000000000002.db");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    match Index::open(&link) {
        Err(CoreError::IndexCorrupt { message, .. }) => assert_eq!(
            message,
            "it is not a saved scan's file: a symbolic link, not followed"
        ),
        other => panic!("{other:?}"),
    }
    // Wakes the writer: a reader that opens and goes.
    drop(fs::File::open(&fifo).unwrap());
    writer.join().unwrap();
}

/// What a FIFO renamed over a saved scan's path does to its open: `at`
/// says when, `by_name` whether `SQLite` is handed the path even where the
/// descriptor has a name; the open's deadline is a second. The scan's
/// summary, or the refusal, within 30 s, and how long the open took.
fn swapped(
    env: &TestEnv,
    after: bool,
    by_name: bool,
) -> (
    Result<query::SummaryBytes, String>,
    std::time::Duration,
    PathBuf,
    PathBuf,
) {
    use std::time::Duration;
    let mut tree = MemProvider::new("/t");
    for f in 0..50u64 {
        tree.file(format!("d/f{f}"), f);
    }
    let dir = env.tmp_dir().join(format!("swap-{after}-{by_name}"));
    let file = small_index(&dir, &tree, "000000000001", 0);
    let fifo = dir.join("fifo");
    mkfifo(env, &fifo);
    let swap: Box<dyn Fn() + Send> = {
        let (fifo, file) = (fifo.clone(), file.clone());
        Box::new(move || fs::rename(&fifo, &file).unwrap())
    };
    let opening = super::Opening {
        deadline: Duration::from_secs(1),
        by_name,
        before: (!after).then_some(swap),
        ..super::Opening::default()
    };
    let opening = if after {
        let (fifo, file) = (fifo.clone(), file.clone());
        super::Opening {
            after: Some(Box::new(move || fs::rename(&fifo, &file).unwrap())),
            ..opening
        }
    } else {
        opening
    };
    let at = file.clone();
    let started = std::time::Instant::now();
    let answer = within(Duration::from_secs(30), move || {
        Index::opened(&at, None, &opening)
            .map(|index| {
                let summary = query::summary(&index, &[]);
                assert!(index.failure().is_none(), "{:?}", index.failure());
                summary
            })
            .map_err(|e| match e {
                CoreError::IndexCorrupt { message, .. } => message,
                other => panic!("{other:?}"),
            })
    });
    (answer, started.elapsed(), file, dir)
}

/// The summary of the scan [`swapped`] writes, read before any swap.
fn unswapped(env: &TestEnv) -> query::SummaryBytes {
    let mut tree = MemProvider::new("/t");
    for f in 0..50u64 {
        tree.file(format!("d/f{f}"), f);
    }
    let file = small_index(&env.tmp_dir().join("unswapped"), &tree, "000000000001", 0);
    query::summary(&Index::open(&file).unwrap(), &[])
}

/// Whether this platform names an open descriptor for `SQLite` (macOS's
/// `/dev/fd/N`).
fn descriptors_named(env: &TestEnv) -> bool {
    let file = env.tmp_dir().join("named");
    fs::write(&file, b"x").unwrap();
    duscope_walk::descriptor_path(&fs::File::open(&file).unwrap())
        .unwrap()
        .is_some()
}

/// Wakes the open parked on the FIFO at `file`, past its deadline, with a
/// writer that opens and goes: the test leaves no thread waiting.
fn wake(file: &Path) {
    drop(fs::OpenOptions::new().write(true).open(file).unwrap());
}

/// A FIFO renamed over the scan's path between the open's check and
/// `SQLite`'s open (that window, a `#[cfg(test)]`-only swap through the
/// open's hook): on macOS `SQLite` opens the checked file's descriptor by
/// its name, `/dev/fd/N`, and the scan answers as it did; on Linux, which
/// has no such name, `SQLite` opens the path, waits for a writer, and the
/// open fails at its deadline. Handed the path as Linux is, macOS fails at
/// the deadline too: no open waits past it.
#[test]
fn p5_sec_11_a_fifo_swapped_in_before_sqlites_open_never_holds_it() {
    use std::time::Duration;
    let env = TestEnv::new();
    let own = unswapped(&env);
    let in_time = |answer: Result<query::SummaryBytes, String>, took: Duration, file: &Path| {
        assert_eq!(
            answer.unwrap_err(),
            "it could not be opened in time: SQLite's open of it took more than 1 s, as an \
             open of a FIFO put at its path does"
        );
        assert!(took >= Duration::from_secs(1), "{took:?}");
        assert!(took < Duration::from_secs(10), "{took:?}");
        wake(file);
    };
    let (answer, took, file, _) = swapped(&env, false, false);
    if descriptors_named(&env) {
        assert_eq!(
            answer.unwrap(),
            own,
            "the checked file, read through its descriptor"
        );
        assert!(took < Duration::from_secs(1), "{took:?}");
    } else {
        in_time(answer, took, &file);
    }
    let (answer, took, file, _) = swapped(&env, false, true);
    in_time(answer, took, &file);
}

/// A FIFO renamed over the path once `SQLite` has opened the scan is never
/// opened: the budget is drawn from the file the open checked, where an
/// earlier build opened the path again for it and waited there (the FIFO's
/// second place to wait, and a file swapped in lending its budget).
#[test]
fn p5_sec_11_the_budget_is_drawn_from_the_checked_file() {
    use std::time::Duration;
    let env = TestEnv::new();
    let own = unswapped(&env);
    let (answer, took, _, _) = swapped(&env, true, false);
    assert_eq!(answer.unwrap(), own);
    assert!(took < Duration::from_secs(1), "{took:?}");
    let (answer, took, _, _) = swapped(&env, true, true);
    assert_eq!(answer.unwrap(), own);
    assert!(took < Duration::from_secs(1), "{took:?}");
}

/// The bytes of the saved scan at `honest` with a virtual generated column
/// added to `files`, whose expression runs `char` and `unicode`, functions
/// the sandbox refuses in the person's own statement.
/// Nothing else changes: only the schema's pages differ.
fn generated(honest: &Path) -> Vec<u8> {
    let copy = honest.with_extension("generated");
    fs::copy(honest, &copy).unwrap();
    Connection::open(&copy)
        .unwrap()
        .execute_batch(
            "ALTER TABLE files ADD COLUMN g GENERATED ALWAYS AS \
             (char(114, 97, 110) || unicode('Z')) VIRTUAL",
        )
        .unwrap();
    let bytes = fs::read(&copy).unwrap();
    fs::remove_file(&copy).unwrap();
    bytes
}

/// What `connect_again`, the sandbox's connection, answers once the file
/// has changed: the refusal's message, or what `SELECT g FROM files` read
/// through a connection that should not have been made.
fn sandbox_refusal(index: &Index) -> String {
    match index.connect_again() {
        Err(CoreError::IndexCorrupt { message, .. }) => message,
        Err(other) => panic!("{other:?}"),
        Ok(db) => panic!(
            "the sandbox's connection was made, unchecked: SELECT g FROM files answers {:?}",
            db.query_row("SELECT g FROM files", [], |row| row.get::<_, String>(0))
        ),
    }
}

/// A `query --sql` of `sql` on `index`, within 30 s: its rows, or its
/// error.
fn sandboxed(index: Index, sql: &'static str) -> Result<String, CoreError> {
    use std::time::Duration;
    within(Duration::from_secs(30), move || {
        let q = query::SqlQuery {
            sql,
            max_rows: 10,
            timeout: Duration::from_secs(5),
            root_id: 0,
        };
        query::sql(&index, &q).map(|result| format!("{:?}", result.rows))
    })
}

/// P5-SEC-11: `query --sql`'s sandbox checks its own
/// connection as the open checks the reader's, before any statement runs
/// on it. The checked file rewritten in place after the open (the same
/// inode, written from its first byte, as its owner can) with a generated
/// column, which the sandbox's connection would have loaded and run, is
/// refused `index_corrupt`, by `connect_again` and by `query --sql`.
/// Before, `connect_again` made the connection, and `SELECT g` answered
/// `ran90`.
#[test]
fn p5_sec_11_the_sandbox_checks_a_file_rewritten_in_place() {
    use std::os::unix::fs::{FileExt, MetadataExt};
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&env.tmp_dir().join("in-place"), &tree, "000000000001", 0);
    let bytes = generated(&file);
    let index = Index::open(&file).unwrap();
    let inode = fs::metadata(&file).unwrap().ino();
    let writer = fs::OpenOptions::new().write(true).open(&file).unwrap();
    writer.write_all_at(&bytes, 0).unwrap();
    writer.set_len(bytes.len() as u64).unwrap();
    drop(writer);
    assert_eq!(fs::metadata(&file).unwrap().ino(), inode, "the same inode");
    assert_eq!(
        sandbox_refusal(&index),
        "files.g is not a plain nullable column"
    );
    match sandboxed(index, "SELECT g FROM files") {
        Err(CoreError::IndexCorrupt { message, .. }) => {
            assert_eq!(message, "files.g is not a plain nullable column");
        }
        other => panic!("{other:?}"),
    }
}

/// P5-SEC-11: the same file renamed over the path after the
/// open, where `SQLite` is handed the path (Linux, and here by `by_name` on
/// every platform): the sandbox's connection opens it by name and is
/// refused, its schema checked before any statement runs on it.
#[test]
fn p5_sec_11_the_sandbox_checks_a_file_renamed_in_by_name() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let dir = env.tmp_dir().join("by-name");
    let file = small_index(&dir, &tree, "000000000001", 0);
    let swapped = dir.join("swapped");
    fs::write(&swapped, generated(&file)).unwrap();
    let opening = super::Opening {
        by_name: true,
        ..super::Opening::default()
    };
    let index = Index::opened(&file, None, &opening).unwrap();
    fs::rename(&swapped, &file).unwrap();
    assert_eq!(
        sandbox_refusal(&index),
        "files.g is not a plain nullable column"
    );
    match sandboxed(index, "SELECT g FROM files") {
        Err(CoreError::IndexCorrupt { message, .. }) => {
            assert_eq!(message, "files.g is not a plain nullable column");
        }
        other => panic!("{other:?}"),
    }
}

/// `query --sql`'s sandbox reads the file its index checked, or refuses:
/// it never reads what the path names now unchecked. Once the scan is
/// open, a scan with a generated column, and then a FIFO, are renamed over
/// its path. Where the platform names the checked descriptor (macOS's
/// `/dev/fd/N`), the statement answers from the checked file both times.
/// Where it names none (Linux), the sandbox opens the path: the file with
/// the generated column is refused as its schema is checked, and the
/// FIFO fails the open at the deadline (a second here), `index_corrupt`,
/// its thread parked until the FIFO's writer comes.
#[test]
fn p5_sec_11_the_sandbox_reads_the_checked_file() {
    use std::time::Duration;
    let env = TestEnv::new();
    let named = descriptors_named(&env);
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let dir = env.tmp_dir().join("sandbox");
    let file = small_index(&dir, &tree, "000000000001", 0);
    let opening = super::Opening {
        deadline: Duration::from_secs(1),
        ..super::Opening::default()
    };
    let swapped = dir.join("swapped");
    fs::write(&swapped, generated(&file)).unwrap();
    let index = Index::opened(&file, None, &opening).unwrap();
    let again = index.again().unwrap();
    fs::rename(&swapped, &file).unwrap();
    let answer = sandboxed(index, "SELECT count(*), path(0) FROM files");
    if named {
        assert_eq!(answer.unwrap(), r#"[[Integer(1), Text("/t")]]"#);
    } else {
        match answer {
            Err(CoreError::IndexCorrupt { message, .. }) => {
                assert_eq!(message, "files.g is not a plain nullable column");
            }
            other => panic!("{other:?}"),
        }
    }
    let fifo = dir.join("fifo");
    mkfifo(&env, &fifo);
    fs::rename(&fifo, &file).unwrap();
    let answer = sandboxed(again, "SELECT count(*), path(0) FROM files");
    if named {
        assert_eq!(answer.unwrap(), r#"[[Integer(1), Text("/t")]]"#);
    } else {
        match answer {
            Err(CoreError::IndexCorrupt { message, .. }) => assert_eq!(
                message,
                "it could not be opened in time: SQLite's open of it took more than 1 s, as an \
                 open of a FIFO put at its path does"
            ),
            other => panic!("{other:?}"),
        }
        wake(&file);
    }
}

/// What the open of the scan at `file` answers under `opening`: the
/// root's path, or the refusal's message.
fn opened_as(file: &Path, opening: super::Opening) -> Result<PathBuf, String> {
    let file = file.to_owned();
    within(std::time::Duration::from_secs(30), move || {
        Index::opened(&file, None, &opening)
            .map(|index| index.root_path().to_owned())
            .map_err(|e| match e {
                CoreError::IndexCorrupt { message, .. } => message,
                other => panic!("{other:?}"),
            })
    })
}

/// Two honest scans, of `/t` and `/elsewhere`, the first under `dir`, the
/// second in a directory beside it, and `/elsewhere`'s file.
fn two_scans(dir: &Path) -> (PathBuf, PathBuf) {
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(dir, &tree, "000000000001", 0);
    let mut other = MemProvider::new("/elsewhere");
    other.file("y", 2);
    let outside = small_index(&dir.with_extension("outside"), &other, "000000000002", 0);
    (file, outside)
}

/// P5-SEC-11: a symbolic link renamed over the scan's path
/// between the check and `SQLite`'s open, where `SQLite` is handed the path
/// (Linux, here by `by_name`), is refused, `index_corrupt`, in
/// `open_regular`'s words: `SQLite` opens with `SQLITE_OPEN_NOFOLLOW`.
/// Before, it was followed, and the open answered from the scan it led
/// to, outside the index directory.
#[test]
fn p5_sec_11_a_link_renamed_in_by_name_is_refused() {
    let env = TestEnv::new();
    let dir = env.tmp_dir().join("link");
    let (file, outside) = two_scans(&dir);
    let link = dir.join("link");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let swap = {
        let (link, file) = (link.clone(), file.clone());
        move || fs::rename(&link, &file).unwrap()
    };
    let opening = super::Opening {
        by_name: true,
        before: Some(Box::new(swap)),
        ..super::Opening::default()
    };
    assert_eq!(
        opened_as(&file, opening),
        Err("it is not a saved scan's file: a symbolic link, not followed".to_owned())
    );
    assert!(fs::symlink_metadata(&file).unwrap().is_symlink());
}

/// P5-SEC-11: an index directory that is itself a symbolic link
/// to a real one, which `--scan`'s resolution allows, still opens an honest
/// scan, by its descriptor's name and by its path: the path `SQLite` is
/// handed has its directory made canonical first, so no component of it
/// is a link.
#[test]
fn p5_sec_11_an_index_directory_reached_through_a_link_opens() {
    let env = TestEnv::new();
    let real = env.tmp_dir().join("real");
    let (file, _) = two_scans(&real);
    let linked = env.tmp_dir().join("linked");
    std::os::unix::fs::symlink(&real, &linked).unwrap();
    let through = linked.join(file.strip_prefix(&real).unwrap());
    for by_name in [false, true] {
        let opening = super::Opening {
            by_name,
            ..super::Opening::default()
        };
        assert_eq!(
            opened_as(&through, opening),
            Ok(PathBuf::from("/t")),
            "by_name {by_name}"
        );
    }
    // A second connection, the sandbox's included, opens as the first.
    let opening = super::Opening {
        by_name: true,
        ..super::Opening::default()
    };
    let index = Index::opened(&through, None, &opening).unwrap();
    assert!(index.connect_again().is_ok());
    assert!(index.again().is_ok());
}

/// P5-SEC-11: where the platform names
/// descriptors and the name fails (its lookup failing 64 times, or
/// reporting another file), the open is refused, `index_corrupt`, and
/// `SQLite` is never handed the path: another honest scan renamed over the
/// path before `SQLite`'s open is not read. The name's failure is the
/// test's, through the open's seam, so this runs on every platform.
/// Before, the open fell back to the path and answered from the other
/// scan.
#[test]
fn p5_sec_11_a_descriptor_name_that_fails_refuses_the_open() {
    let env = TestEnv::new();
    let dir = env.tmp_dir().join("name-fails");
    let (file, outside) = two_scans(&dir);
    let swap = {
        let (outside, file) = (outside.clone(), file.clone());
        move || fs::rename(&outside, &file).unwrap()
    };
    let opening = super::Opening {
        name: |_| Err(std::io::Error::other("the test's failure")),
        before: Some(Box::new(swap)),
        ..super::Opening::default()
    };
    assert_eq!(
        opened_as(&file, opening),
        Err(
            "it could not be opened: the system did not name the file it checked (the test's \
             failure)"
                .to_owned()
        )
    );
}

/// The descriptors this process holds open on the file whose device and
/// inode are `(dev, ino)`, as `/proc/self/fd` (Linux) or `/dev/fd` (macOS)
/// lists them.
fn descriptors_on(dev: u64, ino: u64) -> usize {
    use std::os::unix::fs::MetadataExt;
    let fds = ["/proc/self/fd", "/dev/fd"]
        .into_iter()
        .find(|dir| Path::new(dir).is_dir())
        .unwrap();
    fs::read_dir(fds)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|fd| fs::metadata(fd.path()).ok())
        .filter(|meta| meta.ino() == ino && (meta.dev() == dev || fds == "/dev/fd"))
        .count()
}

/// P5-SEC-11: an open parked on a FIFO renamed over the path
/// (by name, as on Linux) holds no descriptor of the process once it is
/// abandoned at its deadline, and the process leaves no more than a cap of
/// them parked: past it, the open is refused at once, no thread started
/// (the FIFO swapped in then has no reader). Here the cap is 3, counted
/// apart from the process's own. The three opens it holds wait for a
/// deadline of 100 ms; the open past it is given 10 s, so that a refusal
/// at once is told from a wait for the deadline on a loaded machine too.
/// The FIFOs' writers then wake each parked open, and the count goes back
/// to 0.
#[test]
fn p5_sec_11_no_descriptor_is_parked_and_parked_opens_are_capped() {
    use std::os::unix::fs::MetadataExt;
    use std::time::{Duration, Instant};

    let env = TestEnv::new();
    let parked: &'static super::Parked = Box::leak(Box::new(super::Parked::new(3)));
    let dir = env.tmp_dir().join("parked");
    let (template, _) = two_scans(&dir);
    // Each round's checked file keeps a link of the test's, out of the
    // index directory, until its descriptors are counted. The swap takes
    // its link at `file`; freed, its inode's number could go to a file a
    // test beside this one makes and holds open (ext4 gives freed numbers
    // again soon), which the count would take for the checked file. A link
    // holds no descriptor, so the count is still of the open's alone.
    let kept = env.tmp_dir().join("kept");
    fs::create_dir(&kept).unwrap();
    let mut fifos = Vec::new();
    for round in 0..4 {
        // A path of the round's own, its FIFO left there until the test
        // ends: an open's thread that load holds back past the deadline
        // still opens its own round's FIFO, never a later round's file.
        let file = dir.join(format!("00000000001{round}.db"));
        fs::copy(&template, &file).unwrap();
        let checked = fs::metadata(&file).unwrap();
        let keep = kept.join(format!("round-{round}"));
        fs::hard_link(&file, &keep).unwrap();
        let fifo = dir.join(format!("fifo-{round}"));
        mkfifo(&env, &fifo);
        fifos.push(fifo.clone());
        let swap = {
            let (fifo, file, beside) = (fifo, file.clone(), dir.join("swap"));
            move || {
                fs::hard_link(&fifo, &beside).unwrap();
                fs::rename(&beside, &file).unwrap();
            }
        };
        // A parked open's time is checked from below alone, which load only
        // lengthens: its deadline can be short. The refusal's is checked
        // from above, under 5 s, half its deadline. Measured on an 18-core
        // Mac, debug build, in 79 runs at load 16 to 46, alone or among the
        // crate's tests: at most 15 ms. The most seen, in a run of the
        // workspace's tests, was 159 ms.
        let deadline = if round < 3 {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(10)
        };
        let opening = super::Opening {
            deadline,
            by_name: true,
            parked,
            before: Some(Box::new(swap)),
            ..super::Opening::default()
        };
        let started = Instant::now();
        let answer = opened_as(&file, opening);
        let took = started.elapsed();
        if round < 3 {
            assert_eq!(
                answer,
                Err(
                    "it could not be opened in time: SQLite's open of it took more than 0.1 s, \
                     as an open of a FIFO put at its path does"
                        .to_owned()
                ),
            );
            assert!(took >= Duration::from_millis(100), "{took:?}");
            assert_eq!(parked.opens(), round + 1);
        } else {
            let message = answer.unwrap_err();
            assert!(
                message.starts_with(
                    "it could not be opened: an earlier open of a saved scan is still waiting"
                ),
                "{message}"
            );
            assert!(took < Duration::from_secs(5), "{took:?}");
            assert_eq!(parked.opens(), 3);
            // No thread opened the FIFO: a writer finds no reader and
            // waits, until the test's own reader comes.
            let (done, opened) = std::sync::mpsc::channel();
            let writer = {
                let fifo = fifos[3].clone();
                std::thread::spawn(move || {
                    let open = fs::OpenOptions::new().write(true).open(&fifo);
                    let _ = done.send(());
                    drop(open);
                })
            };
            assert!(
                opened.recv_timeout(Duration::from_millis(300)).is_err(),
                "a reader waits on the FIFO: a thread was started"
            );
            drop(fs::File::open(&fifos[3]).unwrap());
            writer.join().unwrap();
        }
        assert_eq!(
            descriptors_on(checked.dev(), checked.ino()),
            0,
            "a descriptor of the checked file is held after round {round}"
        );
        fs::remove_file(&keep).unwrap();
    }
    // Each parked open wakes as its FIFO's writer comes, and takes itself
    // off the count as its thread returns.
    let woken = fifos[..3].to_vec();
    within(Duration::from_secs(10), move || {
        for fifo in &woken {
            wake(fifo);
        }
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while parked.opens() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(parked.opens(), 0);
}

/// A directory's row whose `n_dirs` is negative, which no
/// writer gives, reads as the most a count holds rather than overflowing
/// (a debug build panicked adding the directory itself to it).
#[test]
fn p5_sec_11_a_negative_directory_count_saturates() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("a/x", 1);
    let file = small_index(&env.tmp_dir().join("negative"), &tree, "000000000001", 0);
    Connection::open(&file)
        .unwrap()
        .execute_batch("UPDATE dirs SET n_dirs = -1")
        .unwrap();
    let index = Index::open(&file).unwrap();
    for id in [0, index.lookup([b"a".as_slice()]).unwrap()] {
        assert_eq!(index.node(id).dir_count, u64::MAX);
    }
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

/// An honest scan opens while other threads look up its descriptor's name,
/// `/dev/fd/N`, as other duscope processes holding their own descriptor
/// `N` do: on macOS some of those lookups fail with `EBADF` for a moment,
/// `SQLite`'s own among them, which failed about one open of an honest
/// scan in 130 (`index_corrupt`, "unable to open database file") while
/// four index benchmarks ran at once. The open is tried again
/// (`NAME_TRIES`). A race opens the scan 2,000 times, every open answered.
/// On a loaded machine the four threads may not be scheduled while it
/// runs: then none of their lookups fails, the race did not run, and it is
/// run again, `RACES` times at most, `AGAIN` apart, as in the walk crate's
/// `p5_sec_11_the_descriptor_name_is_given_while_others_look_it_up`. If
/// none ever runs, the test fails.
#[test]
fn p5_sec_11_an_honest_scan_opens_while_others_look_its_name_up() {
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Duration;

    use super::{Opening, connect_held};

    // Measured on an 18-core Mac, debug build, in 90 runs at load 22 to
    // 100: every first race ran, 0.43 to 11 s long, with at least 28,000
    // lookups of the others failing. A race is 2,000 opens long: 10 races
    // that did not run took 12 s or more at load 41, far past the 1.4 s
    // that the walk crate's twin of this test outlasts with its 50.
    const RACES: u32 = 10;
    const AGAIN: Duration = Duration::from_millis(20);

    /// Sets `stop` as a race ends, by a panic too: the four threads end and
    /// their scope returns.
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    let env = TestEnv::new();
    if !descriptors_named(&env) {
        return;
    }
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&env.tmp_dir().join("looked-up"), &tree, "000000000001", 0);
    let mut held = duscope_walk::open_regular(&file).unwrap();
    let name = PathBuf::from(format!("/dev/fd/{}", held.as_raw_fd()));
    // Race `n`: 2,000 opens of the scan through `held`, each answering its
    // one file, while four threads look its name up; how many of their
    // lookups failed, and `held` back.
    let race = |n: u32, mut held: fs::File| {
        let stop = AtomicBool::new(false);
        let failed = AtomicU32::new(0);
        let (refused, held) = std::thread::scope(|s| {
            let _stop = Stop(&stop);
            for _ in 0..4 {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        if fs::symlink_metadata(&name).is_err() {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
            let mut refused = Vec::new();
            for _ in 0..2_000 {
                held = match connect_held(&file, held, &Opening::default()) {
                    Ok((db, back)) => {
                        let files: i64 = db
                            .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
                            .unwrap();
                        assert_eq!(files, 1, "race {n}");
                        back
                    }
                    Err(e) => {
                        refused.push(e);
                        duscope_walk::open_regular(&file).unwrap()
                    }
                };
            }
            (refused, held)
        });
        assert_eq!(refused, Vec::<String>::new(), "race {n}");
        (failed.into_inner(), held)
    };
    let mut raced = false;
    for n in 1..=RACES {
        if n > 1 {
            std::thread::sleep(AGAIN);
        }
        let (failed, back) = race(n, held);
        held = back;
        if failed > 0 {
            raced = true;
            break;
        }
    }
    assert!(
        raced,
        "no lookup of the others failed in {RACES} races: the race this test is about did not run"
    );
}

/// The integer that begins the index cell at `at` on `page` (NULL as -1).
fn first_key(page: &[u8], at: usize) -> i64 {
    let (_, i) = read_varint(page, at);
    let (header, j) = read_varint(page, i);
    let (kind, _) = read_varint(page, j);
    let body = i + usize::try_from(header).unwrap();
    match kind {
        0 => -1,
        8 | 9 => i64::try_from(kind).unwrap() - 8,
        1..=6 => {
            let n = [0, 1, 2, 3, 4, 6, 8][usize::try_from(kind).unwrap()];
            let mut v = i64::from(i8::from_be_bytes([page[body]]));
            for b in &page[body + 1..body + n] {
                v = (v << 8) | i64::from(*b);
            }
            v
        }
        other => panic!("a key of serial type {other}"),
    }
}

/// Adds to the index b-tree `index` of the scan at `file` one cell claiming
/// a payload of `claim` bytes: a record of the
/// 8-byte integer `key`, a BLOB filling the claim and rowid 0, inserted in
/// key order on the index's root page, a leaf; its overflow chain one page
/// that points to itself, and the header claiming the pages the payload
/// needs. The length past what was written is a hole, or, with `real`,
/// written: data that hold the claim. Every table row stays the honest
/// one.
fn key_claim(file: &Path, index: &str, key: i64, claim: usize, real: bool) {
    use std::io::Write;
    let db = Connection::open(file).unwrap();
    let root: i64 = db
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = ?1",
            [index],
            |row| row.get(0),
        )
        .unwrap();
    drop(db);
    let root = usize::try_from(root).unwrap();
    let mut data = fs::read(file).unwrap();
    let size = usize::from(u16::from_be_bytes([data[16], data[17]]));
    assert_eq!(data[20], 0, "no reserved bytes");
    let pages = data.len() / size;
    let at = (root - 1) * size;
    let page = &mut data[at..at + size];
    assert_eq!(page[0], 0x0a, "{index}'s root is not an index leaf");
    let be16 = |b: &[u8]| usize::from(u16::from_be_bytes([b[0], b[1]]));
    let cells = be16(&page[3..5]);
    let content = match be16(&page[5..7]) {
        0 => 65_536,
        n => n,
    };
    let mut pointers: Vec<usize> = (0..cells).map(|k| be16(&page[8 + 2 * k..])).collect();
    let pos = pointers
        .iter()
        .filter(|&&p| first_key(page, p) <= key)
        .count();
    // The record: header [size, 6, the BLOB's type, 1], body [key, the
    // BLOB, rowid 0].
    let mut blob = claim - 12;
    let header = loop {
        let mut header = vec![0u8, 6];
        header.extend(varint(12 + 2 * u64::try_from(blob).unwrap()));
        header.push(1);
        header[0] = u8::try_from(header.len()).unwrap();
        if header.len() + 8 + blob + 1 == claim {
            break header;
        }
        blob -= 1;
    };
    let usable = size;
    let most = (usable - 12) * 64 / 255 - 23;
    let least = (usable - 12) * 32 / 255 - 23;
    let surplus = least + (claim - least) % (usable - 4);
    let local = if surplus <= most { surplus } else { least };
    let overflow = u32::try_from(pages + 1).unwrap();
    let mut cell = varint(u64::try_from(claim).unwrap());
    cell.extend(&header);
    cell.extend(key.to_be_bytes());
    cell.resize(cell.len() + local - header.len() - 8, b'z');
    cell.extend(overflow.to_be_bytes());
    let start = content - cell.len();
    assert!(
        start >= 8 + 2 * (cells + 1),
        "no room on {index}'s root page"
    );
    page[start..start + cell.len()].copy_from_slice(&cell);
    pointers.insert(pos, start);
    for (k, p) in pointers.iter().enumerate() {
        page[8 + 2 * k..10 + 2 * k].copy_from_slice(&u16::try_from(*p).unwrap().to_be_bytes());
    }
    page[3..5].copy_from_slice(&u16::try_from(cells + 1).unwrap().to_be_bytes());
    page[5..7].copy_from_slice(&u16::try_from(start).unwrap().to_be_bytes());
    // The overflow page: it points to itself.
    data.extend(overflow.to_be_bytes());
    data.resize(data.len() + size - 4, 0);
    let claimed = (pages + 1).max(claim.div_ceil(usable) + 20);
    data[28..32].copy_from_slice(&u32::try_from(claimed).unwrap().to_be_bytes());
    let mut out = fs::File::create(file).unwrap();
    out.write_all(&data).unwrap();
    let length = claimed * size;
    if real {
        let filler = vec![b'z'; 1 << 20];
        let mut written = data.len();
        while written < length {
            let n = filler.len().min(length - written);
            out.write_all(&filler[..n]).unwrap();
            written += n;
        }
        out.sync_all().unwrap();
    } else {
        out.set_len(u64::try_from(length).unwrap()).unwrap();
    }
}

/// A scan of directories with subdirectories and files of sizes apart, for
/// the claims.
fn claimed_scan(dir: &Path) -> PathBuf {
    let mut tree = MemProvider::new("/t");
    for d in 0..4u64 {
        for s in 0..3u64 {
            tree.file(format!("d{d}/s{s}/f"), (d * 10 + s + 1) * 10_000);
        }
        tree.file(format!("d{d}/g"), (d + 1) * 5_000);
    }
    small_index(dir, &tree, "000000000001", 0)
}

/// A cell of `dirs_parent_name` claiming 64 MiB over a sparse length:
/// `SQLite` copies an overflowing index cell whole before
/// comparing it, so every seek that met it cost its claim in memory, 266 MB
/// at a claim of 256 MiB, while the verb answered. The file holds less than
/// half the pages it claims, so it is refused at open, where the filesystem
/// maps holes (every one a test's directory is on).
#[test]
fn p5_sec_11_a_key_claiming_a_sparse_length_is_refused_at_open() {
    let env = TestEnv::new();
    let file = claimed_scan(&env.tmp_dir().join("sparse"));
    let honest = query::top(&Index::open(&file).unwrap(), &TopQuery::default());
    let n: i64 = Connection::open(&file)
        .unwrap()
        .query_row("SELECT count(*) FROM dirs", [], |row| row.get(0))
        .unwrap();
    key_claim(&file, "dirs_parent_name", 0, 64 << 20, false);
    let message = refused(&file);
    assert!(
        message.starts_with("it claims 16404 pages of 4096 bytes, but the data it holds")
            && message.ends_with("fewer than half: a scan's file holds every page it claims"),
        "{message}"
    );
    // The same cell over a length that is held reads as the honest file
    // under the heap limit (below its 256 MiB): the claim is in the file.
    let held = claimed_scan(&env.tmp_dir().join("held"));
    key_claim(&held, "dirs_parent_name", 0, 8 << 20, true);
    let index = Index::open(&held).unwrap();
    assert_eq!(query::top(&index, &TopQuery::default()), honest);
    assert!(index.failure().is_none(), "{:?}", index.failure());
    assert!(n > 10);
    fs::remove_file(&file).unwrap();
    fs::remove_file(&held).unwrap();
}

/// What a claim of 272 MiB backed by real data does: the file holds
/// what it claims, so it opens, but the copy of the cell, which a
/// comparison makes, needs more than the 256 MiB heap every index
/// connection sets (`HEAP_LIMIT`), so `SQLite` refuses it before
/// allocating and the read fails `index_corrupt`, saying why, where the
/// verb answered before at the cost of the claim. In `dirs_parent_name`,
/// among the root's subdirectories, which `top` of directories reads; in
/// `files_allocated`, among the sizes, which `top --files` walks with
/// seeks past each tie. The file is written whole, 272 MiB, and removed.
fn refused_past_the_heap(index: &str, files: bool) {
    let env = TestEnv::new();
    let file = claimed_scan(&env.tmp_dir().join(index));
    let key = if files {
        Connection::open(&file)
            .unwrap()
            .query_row(
                "SELECT allocated FROM files ORDER BY allocated LIMIT 1 OFFSET 8",
                [],
                |row| row.get(0),
            )
            .unwrap()
    } else {
        0
    };
    key_claim(&file, index, key, 272 << 20, true);
    let opened = Index::open(&file).unwrap();
    let q = TopQuery {
        files,
        limit: Some(10),
        ..TopQuery::default()
    };
    let _ = query::top(&opened, &q);
    let failure = opened.failure();
    fs::remove_file(&file).unwrap();
    let failure = failure.expect("top answered past the heap limit");
    assert!(
        failure.starts_with(
            "a read needed more than the 256 MiB of memory a saved scan is read with ("
        ),
        "{failure}"
    );
    assert!(failure.contains("out of memory"), "{failure}");
}

#[test]
fn p5_sec_11_a_key_claiming_past_the_heap_fails_top() {
    refused_past_the_heap("dirs_parent_name", false);
}

#[test]
fn p5_sec_11_a_size_key_claiming_past_the_heap_fails_top_files() {
    refused_past_the_heap("files_allocated", true);
}

/// An honest scan compressed by APFS (decmpfs, as `ditto --hfsCompression`
/// makes one): its blocks are the compressed bytes, and `SEEK_DATA` finds
/// no data in it, which the budget takes as a filesystem that cannot tell,
/// never as a sparse file: it opens and answers as the file it was copied
/// from, and a claim past its blocks keeps the blocks' pages, not the
/// refusal. Where there is no `ditto` (Linux), or it compressed nothing,
/// there is nothing to read.
#[test]
fn p5_sec_11_an_honest_compressed_copy_answers() {
    use std::os::unix::fs::MetadataExt;

    use super::OnDisk;
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    for d in 0..40u64 {
        for f in 0..200u64 {
            tree.file(format!("dir{d:03}/a-long-repeated-file-name-{f:05}.txt"), f);
        }
    }
    let file = small_index(&dir.join("honest"), &tree, "000000000001", 0);
    let copy = dir.join("000000000002.db");
    let copied = env
        .command("ditto")
        .args(["--noclone", "--hfsCompression"])
        .arg(&file)
        .arg(&copy)
        .status();
    if !copied.is_ok_and(|status| status.success()) {
        return;
    }
    let held = fs::File::open(&copy).unwrap();
    let blocks = held.blocks();
    let length = held.metadata().unwrap().len();
    if blocks * 512 >= length {
        return;
    }
    assert_eq!(held.data(length), Some(0), "decmpfs: no data region");
    let answers = |path: &Path| {
        let index = Index::open(path).unwrap();
        let top = query::top(&index, &TopQuery::default());
        let summary = query::summary(&index, &[]);
        assert!(index.failure().is_none(), "{:?}", index.failure());
        (top, summary)
    };
    assert_eq!(answers(&copy), answers(&file));
    let by_blocks = (blocks * 512).div_ceil(4096) * 8;
    assert_eq!(
        super::budget_pages(by_blocks * 4, 4096, &held),
        Ok(by_blocks)
    );
    assert!(fs::metadata(&copy).unwrap().blocks() > 0);
}

/// P5-SEC-11: the cap counts the opens given up at their
/// deadline and not yet returned, never those still within it. With a cap
/// of 1, an open waiting on a FIFO renamed over its scan (by name, as on
/// Linux), its deadline 20 s away, leaves room for another open, which
/// answers from its own scan; the waiting open then ends as the FIFO's
/// writer comes, within its deadline, and was never counted.
#[test]
fn p5_sec_11_an_open_still_within_its_deadline_is_not_counted_parked() {
    use std::sync::mpsc;
    use std::time::Duration;

    let env = TestEnv::new();
    let parked: &'static super::Parked = Box::leak(Box::new(super::Parked::new(1)));
    let dir = env.tmp_dir().join("in-flight");
    let (honest, _) = two_scans(&dir);
    let file = dir.join("000000000009.db");
    fs::copy(&honest, &file).unwrap();
    let fifo = dir.join("fifo");
    mkfifo(&env, &fifo);
    let (swapped, swap_done) = mpsc::channel();
    let swap = {
        let (fifo, file, beside) = (fifo, file.clone(), dir.join("swap"));
        move || {
            fs::hard_link(&fifo, &beside).unwrap();
            fs::rename(&beside, &file).unwrap();
            let _ = swapped.send(());
        }
    };
    let waiting = {
        let file = file.clone();
        std::thread::spawn(move || {
            let opening = super::Opening {
                deadline: Duration::from_secs(20),
                by_name: true,
                parked,
                before: Some(Box::new(swap)),
                ..super::Opening::default()
            };
            Index::opened(&file, None, &opening).map(|_| ())
        })
    };
    swap_done.recv_timeout(Duration::from_secs(10)).unwrap();
    // Time for the open's thread to start and wait on the FIFO: a few
    // microseconds of work after the swap.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(parked.opens(), 0, "an open within its deadline was counted");
    let beside = super::Opening {
        parked,
        ..super::Opening::default()
    };
    assert_eq!(opened_as(&honest, beside), Ok(PathBuf::from("/t")));
    // The FIFO's writer comes: the waiting open returns, here refused
    // (nothing written to the FIFO is a saved scan), and is never counted.
    within(Duration::from_secs(10), move || wake(&file));
    let answer = within(Duration::from_secs(15), move || waiting.join().unwrap());
    assert!(
        matches!(answer, Err(CoreError::IndexCorrupt { .. })),
        "{answer:?}"
    );
    assert_eq!(parked.opens(), 0);
}

/// P5-SEC-11: an answer that reaches the open's channel
/// as its wait passes the deadline is kept, not dropped with its
/// connection, and the open is not counted parked; with no answer, the
/// open is given up, marked so for its thread, and counted. This is what
/// `connect_held` runs at its deadline (`at_deadline`), here on its own:
/// the instant cannot be met through a real open.
#[test]
fn p5_sec_11_an_answer_at_the_deadline_is_kept() {
    use std::sync::{Mutex, mpsc};

    let parked = super::Parked::new(4);
    let (sent, received) = mpsc::sync_channel(1);
    let abandoned = Mutex::new(false);
    sent.send("the open's answer").unwrap();
    assert_eq!(
        super::at_deadline(&received, &abandoned, &parked),
        Some("the open's answer")
    );
    assert!(!*abandoned.lock().unwrap(), "an answered open was given up");
    assert_eq!(parked.opens(), 0, "an answered open was counted parked");
    assert_eq!(super::at_deadline(&received, &abandoned, &parked), None);
    assert!(*abandoned.lock().unwrap());
    assert_eq!(parked.opens(), 1);
}

/// The directory the open-stack child process works in.
const STACK_DIR: &str = "DUSCOPE_TEST_OPEN_STACK_DIR";

/// P5-SEC-11: the thread `SQLite`'s open runs on has its
/// own stack, [`super::OPEN_STACK`], whatever `RUST_MIN_STACK` says. In a
/// child process whose threads default to 64 KiB, an open by name whose
/// path a 199-link chain is renamed over before `SQLite`'s open is refused,
/// as a link is, where `SQLite`'s resolution of the chain, a frame for each
/// link, would overflow a 64 KiB stack and abort the process (128 KiB
/// overflowed on macOS). The thread the open is called from in the child is
/// given a stack of its own, so only the open's thread is the default's.
#[test]
fn p5_sec_11_the_open_threads_stack_is_its_own_whatever_rust_min_stack_says() {
    let env = TestEnv::new();
    let dir = env.tmp_dir().join("stack");
    let (honest, _) = two_scans(&dir.join("made"));
    fs::copy(&honest, dir.join("000000000009.db")).unwrap();
    let chain = dir.join("chain");
    fs::create_dir(&chain).unwrap();
    std::os::unix::fs::symlink(&honest, chain.join("199")).unwrap();
    for link in (1..199).rev() {
        std::os::unix::fs::symlink(
            chain.join((link + 1).to_string()),
            chain.join(link.to_string()),
        )
        .unwrap();
    }
    let child = "index::reader::tests::p5_sec_11_the_open_stack_in_a_child_process";
    let out = env
        .command(std::env::current_exe().unwrap())
        .args(["--exact", child, "--ignored", "--test-threads", "1"])
        .env(STACK_DIR, &dir)
        .env("RUST_MIN_STACK", "65536")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{:?}\n{stdout}{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("1 passed"),
        "the child did not run: {stdout}"
    );
}

#[test]
#[ignore = "run in a child process by p5_sec_11_the_open_threads_stack_is_its_own_whatever_rust_min_stack_says"]
fn p5_sec_11_the_open_stack_in_a_child_process() {
    // `--ignored` runs (the platform job) reach it without its parent.
    let Some(dir) = std::env::var_os(STACK_DIR).map(PathBuf::from) else {
        return;
    };
    let answer = std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let file = dir.join("000000000009.db");
            let swap = {
                let (head, file) = (dir.join("chain/1"), file.clone());
                move || fs::rename(&head, &file).unwrap()
            };
            let opening = super::Opening {
                by_name: true,
                before: Some(Box::new(swap)),
                ..super::Opening::default()
            };
            Index::opened(&file, None, &opening).map(|_| ())
        })
        .unwrap()
        .join()
        .unwrap();
    match answer {
        Err(CoreError::IndexCorrupt { message, .. }) => assert_eq!(
            message,
            "it is not a saved scan's file: a symbolic link, not followed"
        ),
        other => panic!("{other:?}"),
    }
}

/// A read of a view's ids as one range, for a test to run.
type RangeRead<'r> = &'r dyn Fn(&Subtree<'_, Index>);

/// `/t` holding `a` (1), which holds `b` (2) holding `f` (3) and `d` (4)
/// holding `g` (5), and `c` (6), under `dir`; then changed by `sql`.
fn nested(dir: &Path, sql: &str) -> PathBuf {
    let mut tree = MemProvider::new("/t");
    tree.file("a/b/f", 100).file("a/d/g", 200).dir("c");
    let file = small_index(dir, &tree, "abcdef012345", 1);
    let db = Connection::open(&file).unwrap();
    let dirs: Vec<(u32, String)> = db
        .prepare("SELECT id, CAST(name AS TEXT) FROM dirs WHERE id > 0 ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let names = |ids: &[(u32, &str)]| -> Vec<(u32, String)> {
        ids.iter().map(|(id, n)| (*id, (*n).to_owned())).collect()
    };
    assert_eq!(dirs, names(&[(1, "a"), (2, "b"), (4, "d"), (6, "c")]));
    db.execute_batch(sql).unwrap();
    drop(db);
    file
}

/// A read of a directory's ids as one range, by SQL, through a view of
/// the directory ([`Subtree`]) as every verb asked about it reads it, holds
/// the rows of `dirs` in those ids to the layout first, so that a directory
/// whose `last_id` takes in its later siblings fails, where its verbs read
/// their rows as its own: `top --files`, `by-type` and `summary` counted
/// `c`'s files as `a`'s, under paths that do not exist. Each way the rows
/// can break the layout inside the ids is the index's failed read, worded
/// as a walk of the tree words it, whichever range read meets it first; the
/// root's ids are the scan's, and hold nothing more.
#[test]
fn p5_core_18_a_range_read_holds_its_directorys_rows_to_the_layout_first() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for (case, sql, failure) in [
        (
            "stretched",
            "UPDATE dirs SET last_id = 6 WHERE id = 1",
            "dirs row 6: its parent_id 0 and last_id 6 put it outside the subtree of the entry \
             1, which ends at 6",
        ),
        (
            "adopted",
            "UPDATE dirs SET parent_id = 2 WHERE id = 4",
            "dirs row 1: its last_id takes in id 4 as a directory, which is not a directory \
             whose parent_id is 1",
        ),
        (
            "as-a-file",
            "UPDATE dirs SET files_end = 2 WHERE id = 1",
            "dirs row 1: its files_end takes in id 2 as a file, which is not a file whose \
             parent_id is 1",
        ),
        (
            "unfilled",
            "UPDATE dirs SET files_end = 2 WHERE id = 2",
            "dirs row 2: the subtrees of its subdirectories do not fill its ids from \
             files_end + 1 to last_id (files_end 2, last_id 3)",
        ),
    ] {
        let file = nested(&dir.join(case), sql);
        let reads: [(&str, RangeRead<'_>); 5] = [
            ("largest files", &|a| {
                assert!(query::ranked_files(a, 0, 10, None).is_none());
            }),
            ("volume roots", &|a| {
                let _ = a.volume_roots(0);
            }),
            ("subvolume roots", &|a| {
                let _ = a.subvolume_roots(0);
            }),
            ("automount points", &|a| {
                let _ = a.automount_points(0);
            }),
            ("dataless", &|a| {
                let _ = a.dataless(0);
            }),
        ];
        for (read, by) in reads {
            let index = Index::open(&file).unwrap();
            // The view reads `a`'s row and its path alone.
            let a = Subtree::new(&index, 1);
            assert_eq!(index.failure(), None, "{case} {read}");
            by(&a);
            assert!(
                index.failure().is_some_and(|f| f.starts_with(failure)),
                "{case} {read}: {:?}",
                index.failure()
            );
            // Every read after it is the failed one's: no row of `c` is
            // `a`'s.
            let c = a.node(5);
            assert_eq!(
                (c.kind, c.file_count, c.allocated),
                (Kind::Unknown, 0, 0),
                "{case} {read}"
            );
            match index.held_subtree(1) {
                Ok(()) => {}
                other => panic!("{case} {read}: {other:?}"),
            }
        }
    }
    // The sound rows: held once, and read as they were.
    let index = Index::open(&nested(&dir.join("sound"), "")).unwrap();
    let a = Subtree::new(&index, 1);
    assert_eq!(a.len(), 5);
    assert_eq!(
        query::ranked_files(&a, 0, 10, None).map(|r| r.total_count),
        Some(2)
    );
    assert!(index.held_subtree(1).is_ok());
    assert!(index.held_subtree(4).is_ok());
    assert_eq!(index.failure(), None);
}

/// [`Index::held_subtree`] answers the rows' failure as `index_corrupt`,
/// for a reader that fails where it reads (`explain`, `clean`); a read
/// that failed before is left to whoever made it.
#[test]
fn p5_core_18_a_held_subtree_answers_index_corrupt() {
    let env = TestEnv::new();
    let file = nested(&env.tmp_dir(), "UPDATE dirs SET last_id = 6 WHERE id = 1");
    let index = Index::open(&file).unwrap();
    match index.held_subtree(1) {
        Err(CoreError::IndexCorrupt { message, .. }) => assert!(
            message.starts_with("dirs row 6: its parent_id 0 and last_id 6"),
            "{message}"
        ),
        other => panic!("{other:?}"),
    }
}

/// The path of an entry is built from its parents' names: each step held
/// to lie where its parent's ids place it, as a walk down the tree holds
/// it, so that a path names the entry its row describes. `f` naming `a`,
/// whose ids hold no file, as its parent read as `t/a/f`, which does not
/// exist; `c` naming `d`, whose subtree ends before it, as `t/a/d/c`.
///
/// A step is held to its parent's ids alone: `b` naming the root, whose
/// ids take it in too, breaks the layout only against `a`'s row, which the
/// path does not read. A read of `a`'s ids holds its rows, and `scans
/// --check` and `tree` read them all.
#[test]
fn p5_core_18_a_path_holds_each_step_to_its_parents_ids() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for (case, sql, id, failure) in [
        (
            "file",
            "UPDATE files SET parent_id = 1 WHERE id = 3",
            3,
            "files row 3: its parent_id 1 does not place it: that directory's own files end at \
             1 and its subtree at 5",
        ),
        (
            "dir",
            "UPDATE dirs SET parent_id = 4 WHERE id = 6",
            6,
            "dirs row 6: its parent_id 4 does not place it: that directory's own files end at 5 \
             and its subtree at 5",
        ),
    ] {
        let index = Index::open(&nested(&dir.join(case), sql)).unwrap();
        let _ = index.path(id);
        assert!(
            index.failure().is_some_and(|f| f.starts_with(failure)),
            "{case}: {:?}",
            index.failure()
        );
    }
    let index = Index::open(&nested(
        &dir.join("ancestor"),
        "UPDATE dirs SET parent_id = 0 WHERE id = 2",
    ))
    .unwrap();
    assert_eq!(index.path(3), b"b/f");
    assert_eq!(index.failure(), None);
    let _ = query::ranked_files(&Subtree::new(&index, 1), 0, 10, None);
    assert!(
        index.failure().is_some_and(|f| f.starts_with(
            "dirs row 2: its parent_id 0 and last_id 3 put it outside the subtree of the entry 1"
        )),
        "{:?}",
        index.failure()
    );
    let index = Index::open(&nested(&dir.join("sound"), "")).unwrap();
    assert_eq!(index.path(3), b"a/b/f");
    assert_eq!(index.path(6), b"c");
    assert_eq!(index.failure(), None);
}

/// A row of `files` is never a directory: one of kind `dir` is the
/// index's failed read, where `top --files` listed it as a directory, with
/// a directory's handle and none of its files.
#[test]
fn p5_core_18_a_file_row_of_kind_dir_is_refused() {
    let env = TestEnv::new();
    let file = nested(&env.tmp_dir(), "UPDATE files SET kind = 'dir' WHERE id = 3");
    let index = Index::open(&file).unwrap();
    let node = index.node(3);
    assert!(!node.is_dir(), "{node:?}");
    assert!(
        index.failure().is_some_and(
            |f| f.starts_with("files row 3: its kind is dir, and files holds no directory")
        ),
        "{:?}",
        index.failure()
    );
}

/// A name below the root that would name another entry joined to a path,
/// which no directory lists and the importer refuses, is the index's
/// failed read: `..` named `t/a/b/..`, the directory `a`; a `/` names an
/// entry further down. A NUL is read as stored; `scans --check` refuses
/// it. A root that is relative or holds a NUL or a `..` component is
/// refused when the file opens; one with a `.` component reads as the
/// directory it names.
#[test]
fn p5_core_18_names_and_the_root_name_the_entries_their_rows_describe() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    for (case, sql, id, failure) in [
        (
            "dot-dot",
            "UPDATE files SET name = CAST('..' AS BLOB) WHERE id = 3",
            3,
            "files row 3: its name is . or ..",
        ),
        (
            "dot",
            "UPDATE dirs SET name = CAST('.' AS BLOB) WHERE id = 2",
            2,
            "dirs row 2: its name is . or ..",
        ),
        (
            "slash",
            "UPDATE files SET name = CAST('x/y' AS BLOB) WHERE id = 5",
            5,
            "files row 5: its name holds a /",
        ),
        (
            "empty",
            "UPDATE files SET name = X'' WHERE id = 5",
            5,
            "files row 5: its name is empty",
        ),
    ] {
        let index = Index::open(&nested(&dir.join(case), sql)).unwrap();
        let _ = index.path(id);
        assert!(
            index.failure().is_some_and(|f| f.starts_with(failure)),
            "{case}: {:?}",
            index.failure()
        );
    }
    let index = Index::open(&nested(
        &dir.join("nul"),
        "UPDATE files SET name = X'670068' WHERE id = 5",
    ))
    .unwrap();
    assert_eq!(index.path(5), b"a/d/g\0h");
    assert_eq!(index.failure(), None);
    let with_root = |case: &str, root: &str| {
        nested(
            &dir.join(format!("root-{case}")),
            &format!(
                "UPDATE scan_meta SET value = CAST(X'{}' AS BLOB) WHERE key = 'root'",
                root.bytes().fold(String::new(), |mut hex, b| {
                    let _ = write!(hex, "{b:02x}");
                    hex
                })
            ),
        )
    };
    for (case, root, why) in [
        ("relative", "t", "is not absolute"),
        ("up", "/t/../etc", "holds a .. component"),
        ("up-at-the-end", "/t/..", "holds a .. component"),
        ("nul", "/t\u{0}x", "holds a NUL byte"),
    ] {
        assert_eq!(
            refused(&with_root(case, root)),
            format!("scan_meta.root {root:?} {why}"),
            "{case}"
        );
    }
    // v0.4.0 saved the root of an import as the file gave it, a `.`
    // component and all: it is the directory it names.
    for (case, root, read) in [
        ("here", "/./t", "/t"),
        ("here-at-the-end", "/t/.", "/t"),
        ("here-inside", "/t/./u/.", "/t/u"),
        ("only-here", "/.", "/"),
    ] {
        let index = Index::open(&with_root(case, root)).unwrap();
        assert_eq!(index.meta().root, read.as_bytes(), "{case}");
        assert_eq!(index.root_path(), Path::new(read), "{case}");
        assert_eq!(index.failure(), None, "{case}");
    }
}

/// `scan_volumes.used_bytes` keeps what each volume's filesystem counts as
/// used, and a file without the column is refused, as one without any other
/// column of the writer's is.
#[test]
fn p5_walk_14_a_volumes_used_bytes_are_kept() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    tree.file("a/x", 10).file("b/y", 20);
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, tree.root_path(), &WalkOptions::default(), |e| {
        let e = match e {
            ScanEvent::Volume(mut v) => {
                v.used_bytes = Some(3 << 30);
                ScanEvent::Volume(v)
            }
            e => e,
        };
        arena.push(e).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let id = ScanId::parse("abcdef012345").unwrap();
    IndexWriter::write(
        &arena,
        &rollup,
        &meta(id.clone(), tree.root_path(), 1),
        &dir,
    )
    .unwrap();
    let file = index_path(&dir, &id);
    let index = Index::open(&file).unwrap();
    let volumes = index.volumes();
    assert_eq!(
        volumes.iter().map(|v| v.used_bytes).collect::<Vec<_>>(),
        [Some(3 << 30)]
    );
    assert_eq!(volumes[0].total_bytes, Some(1 << 40));
    let missing = hostile(
        &dir,
        "no-used",
        "ALTER TABLE scan_volumes DROP COLUMN used_bytes;",
    );
    assert_eq!(refused(&missing), "scan_volumes has no column used_bytes");
}

/// A file of index 2 is another major: the files releases wrote, 2.0 and
/// 2.1, and a 2.2 file a build of `main` before 3.0 wrote, each refused
/// before a table of it is read, whose `unaccounted_bytes` counted the
/// blocks held back for root as used on Linux: an older major
/// ([`crate::index::older_major`]).
#[test]
fn p5_walk_14_an_index_of_major_2_is_refused() {
    let env = TestEnv::new();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/index");
    let mut files = vec![
        ("2.0", fixtures.join("v2.0.db")),
        ("2.1", fixtures.join("v2.1.db")),
    ];
    let marked = hostile(
        &env.tmp_dir(),
        "marked",
        "UPDATE scan_meta SET value = '2.2' WHERE key = 'index_version';",
    );
    files.push(("2.2", marked));
    for (version, file) in files {
        match Index::open(&file) {
            Err(CoreError::IndexVersion { found, .. }) => {
                assert_eq!(found, version);
                assert!(crate::index::older_major(&found), "{found}");
            }
            other => panic!("{version}: {other:?}"),
        }
    }
    // What `scans` counts and `scans --prune` removes: an older major
    // alone, not this one, a newer one, or a version that is not
    // `major.minor`.
    for (version, older) in [
        ("1.0", true),
        ("2.9", true),
        ("3.0", false),
        ("3.7", false),
        ("4.0", false),
        ("10.2", false),
        ("2", false),
        ("2.x", false),
        ("two", false),
        ("", false),
    ] {
        assert_eq!(crate::index::older_major(version), older, "{version:?}");
    }
}

/// P5-CORE-30: an `index_version` that is not text, or not `major.minor`
/// of ASCII digits, is a version this build cannot read, as the format
/// says: `IndexVersion`, never a damaged file, and never read as a
/// version it is not (`+3.0` as 3.0). None of them is an older major.
#[test]
fn p5_core_30_an_index_version_not_text_or_not_major_minor_is_a_version_mismatch() {
    let env = TestEnv::new();
    for (name, value, found) in [
        ("integer", "3", "3 (stored as an integer, not as text)"),
        ("real", "3.0", "3 (stored as a real, not as text)"),
        ("blob", "X'332E30'", "a blob, not text"),
        ("null", "NULL", "NULL, not text"),
        ("signed", "'+3.0'", "+3.0"),
        ("spaced", "' 3.0'", " 3.0"),
        ("three-parts", "'3.0.1'", "3.0.1"),
        ("suffixed", "'3.0x'", "3.0x"),
        ("minus", "'3.-0'", "3.-0"),
    ] {
        let file = hostile(
            &env.tmp_dir(),
            name,
            &format!("UPDATE scan_meta SET value = {value} WHERE key = 'index_version';"),
        );
        match Index::open(&file) {
            Err(CoreError::IndexVersion { found: read, .. }) => {
                assert_eq!(read, found, "{name}");
                assert!(!crate::index::older_major(&read), "{name}");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    for version in ["+2.1", "2.+1", " 2.1", "2.1 "] {
        assert!(!crate::index::older_major(version), "{version:?}");
    }
    // The version as the writer stores it opens.
    let file = hostile(&env.tmp_dir(), "text", "SELECT 1;");
    Index::open(&file).unwrap();
}

/// P5-CORE-30: a read of an id the scan's entries do not reach (one a
/// crafted row names) fails naming the id and `n_entries`, as every other
/// layout failure names what it breaks, never "Query returned no rows".
#[test]
fn p5_core_30_an_id_past_n_entries_fails_naming_it() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&env.tmp_dir(), &tree, "abcdef012345", 1);
    let index = Index::open(&file).unwrap();
    assert_eq!(index.len(), 2);
    let _ = index.node(7);
    let failure = index.failure().unwrap();
    assert_eq!(failure, "a row names id 7, which is not below n_entries 2");
    assert!(!failure.contains("no rows"), "{failure}");
}

/// P5-CORE-30: a saved scan the system will not let duscope open is
/// `IndexUnreadable`, with the system's error kind (`PermissionDenied`
/// for a file of mode 000), not `IndexCorrupt`: the file may be whole. A
/// file gone from its path, a directory or a link there stay what they
/// were: the file's, not the system's.
#[test]
fn p5_core_30_a_scan_the_system_refuses_is_unreadable_not_corrupt() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&env.tmp_dir(), &tree, "abcdef012345", 1);
    if duscope_walk::effective_uid() == 0 {
        duscope_testkit::skip("root opens a file of mode 000");
    } else {
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        let opened = Index::open(&file);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        match opened {
            Err(CoreError::IndexUnreadable {
                kind,
                message,
                file: named,
            }) => {
                assert_eq!(kind, std::io::ErrorKind::PermissionDenied);
                assert_eq!(named, file.display().to_string());
                assert!(
                    message.starts_with(&format!("cannot read the index {}: ", file.display()))
                        && message.contains("Permission denied"),
                    "{message}"
                );
            }
            other => panic!("{other:?}"),
        }
    }
    Index::open(&file).unwrap();
    let gone = env.tmp_dir().join("gone.db");
    let dir = env.tmp_dir().join("dir.db");
    fs::create_dir(&dir).unwrap();
    for path in [gone, dir] {
        assert!(
            matches!(Index::open(&path), Err(CoreError::IndexCorrupt { .. })),
            "{}",
            path.display()
        );
    }
}

/// P5-CORE-30: which of `SQLite`'s errors, met as a saved scan opens or
/// its schema loads, are the system's: a refused open (but of a link), an
/// I/O error (but a short read), `SQLITE_PERM`; never what the file's
/// content decides, nor memory past the limit a crafted file can claim.
#[test]
fn p5_core_30_sqlites_errors_are_the_systems_or_the_files() {
    use rusqlite::ffi;
    use std::io::ErrorKind;

    let error = |code| rusqlite::Error::SqliteFailure(ffi::Error::new(code), None);
    for (code, system) in [
        (ffi::SQLITE_CANTOPEN, Some(ErrorKind::Other)),
        (ffi::SQLITE_IOERR, Some(ErrorKind::Other)),
        (ffi::SQLITE_IOERR_READ, Some(ErrorKind::Other)),
        (ffi::SQLITE_IOERR_FSTAT, Some(ErrorKind::Other)),
        (ffi::SQLITE_PERM, Some(ErrorKind::PermissionDenied)),
        (ffi::SQLITE_CANTOPEN_SYMLINK, None),
        (ffi::SQLITE_IOERR_SHORT_READ, None),
        (ffi::SQLITE_IOERR_NOMEM, None),
        (ffi::SQLITE_NOMEM, None),
        (ffi::SQLITE_CORRUPT, None),
        (ffi::SQLITE_NOTADB, None),
        (ffi::SQLITE_INTERRUPT, None),
    ] {
        assert_eq!(super::system_refusal(&error(code)), system, "{code}");
    }
    assert_eq!(
        super::system_refusal(&rusqlite::Error::QueryReturnedNoRows),
        None
    );
}

/// P5-CORE-30: a system's refusal is the system's only while a regular file
/// is at the scan's name; a directory there (or a FIFO, which `SQLite`
/// opening by the name fails to read), or nothing, is the file's.
#[test]
fn p5_core_30_a_refusal_with_no_regular_file_at_the_name_is_the_files() {
    let env = TestEnv::new();
    let refused = |at: &Path| {
        let unopened = super::Unopened {
            message: "disk I/O error".to_owned(),
            system: Some(std::io::ErrorKind::Other),
        };
        unopened.error(&at.display().to_string(), |message| {
            CoreError::IndexCorrupt {
                file: at.display().to_string(),
                message,
                budget_cut: false,
            }
        })
    };
    let file = env.tmp_dir().join("000000000001.db");
    fs::write(&file, b"x").unwrap();
    assert!(
        matches!(refused(&file), CoreError::IndexUnreadable { .. }),
        "a regular file"
    );
    let dir = env.tmp_dir().join("000000000002.db");
    fs::create_dir(&dir).unwrap();
    assert!(
        matches!(refused(&dir), CoreError::IndexCorrupt { .. }),
        "a directory"
    );
    let gone = env.tmp_dir().join("000000000003.db");
    assert!(
        matches!(refused(&gone), CoreError::IndexCorrupt { .. }),
        "nothing"
    );
}

/// P5-CORE-30: a `scans` the system will not list is an error naming it,
/// never an empty list; one that does not exist, or is not a directory,
/// holds no saved scans.
#[test]
fn p5_core_30_saved_scans_that_cannot_be_listed_are_an_error() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new();
    let dir = env.tmp_dir().join("index");
    assert!(query::index_files(&dir).unwrap().is_empty());
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    small_index(&dir, &tree, "abcdef012345", 1);
    assert_eq!(query::index_files(&dir).unwrap().len(), 1);
    let scans = dir.join("scans");
    if duscope_walk::effective_uid() == 0 {
        duscope_testkit::skip("root lists a directory of mode 000");
    } else {
        fs::set_permissions(&scans, fs::Permissions::from_mode(0o000)).unwrap();
        let listed = query::index_files(&dir);
        fs::set_permissions(&scans, fs::Permissions::from_mode(0o700)).unwrap();
        match listed {
            Err(CoreError::IndexUnreadable { kind, message, .. }) => {
                assert_eq!(kind, std::io::ErrorKind::PermissionDenied);
                assert!(
                    message.starts_with(&format!(
                        "cannot list the saved scans in {}: ",
                        scans.display()
                    )),
                    "{message}"
                );
            }
            other => panic!("{other:?}"),
        }
    }
    let file = env.tmp_dir().join("file-index");
    fs::create_dir(&file).unwrap();
    fs::write(file.join("scans"), b"").unwrap();
    assert!(query::index_files(&file).unwrap().is_empty());
}

/// P5-CORE-30: the latest scan of a path passes over a newer saved scan it
/// cannot read, damaged (cut to half its length, as a copy that stopped
/// leaves it) or refused by the system, and answers from the older one, as
/// before; stderr says which it passed over (the binary's tests read it).
#[test]
fn p5_core_30_latest_passes_over_a_newer_scan_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    small_index(&dir, &tree, "100000000000", DAY);
    let newer = small_index(&dir, &tree, "200000000000", 2 * DAY);
    let latest = || {
        resolve_scan(
            &ScanSelector::Latest,
            &q(&dir, Some(Path::new("/t")), Path::new("/"), 3 * DAY),
            |_: &Index| true,
        )
        .unwrap()
        .unwrap()
        .index
        .meta()
        .scan_id
        .to_string()
    };
    assert_eq!(latest(), "200000000000");
    if duscope_walk::effective_uid() != 0 {
        fs::set_permissions(&newer, fs::Permissions::from_mode(0o000)).unwrap();
        let chosen = latest();
        fs::set_permissions(&newer, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(chosen, "100000000000");
    }
    let length = fs::metadata(&newer).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&newer)
        .unwrap()
        .set_len(length / 2)
        .unwrap();
    assert_eq!(latest(), "100000000000");
}

/// A range read page by page holds each page's rows to the ids it asked
/// for, in order: a row before the page's start or past its end, or not
/// after the row before it, fails the read, `index_corrupt`, and ends the
/// rows, so that each page starts past the start of the one before. A file
/// whose pages lead back to earlier ones has `SQLite` give a page such
/// rows; statements over an honest scan that give them stand in for it.
#[test]
fn p5_sec_24_a_page_with_a_row_out_of_its_range_or_order_is_refused() {
    use super::{FileRow, Paged};
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    for n in 1..=1500 {
        tree.file(format!("f{n:04}"), 1);
    }
    let file = small_index(&env.tmp_dir(), &tree, "000000000001", 0);
    // The ids each read gives before its rows end, and the index's failure.
    let read = |sql: &str, upto: &[u32]| -> (Vec<u32>, Option<String>) {
        let index = Index::open(&file).unwrap();
        let mut rows = Paged::<FileRow>::new(&index, sql, 0, 1500, &[]);
        let mut ids = Vec::new();
        for &upto in upto {
            while let Some(row) = rows.next_upto(upto) {
                ids.push(row.id);
                assert!(ids.len() <= 1500, "{sql}: the rows read on past the range");
            }
        }
        assert!(rows.next().is_none(), "{sql}: the rows end");
        (ids, index.failure())
    };
    let columns = "SELECT id, parent_id, name FROM files";
    let page =
        |condition: &str, order: &str| format!("{columns} WHERE {condition} {order} LIMIT 1024");
    // In order and within the range: every file, a full page then the rest.
    let honest = page("id BETWEEN ?1 AND ?2", "ORDER BY id");
    assert_eq!(read(&honest, &[u32::MAX]), ((1..=1500).collect(), None));
    assert_eq!(read(&honest, &[2, u32::MAX]), ((1..=1500).collect(), None));
    // The second page, from 1025, starts again at the first file.
    let (ids, failure) = read(&page("?1 >= 0 AND id <= ?2", "ORDER BY id"), &[u32::MAX]);
    assert_eq!(ids, (1..=1024).collect::<Vec<u32>>());
    assert_eq!(
        failure.as_deref(),
        Some("files row 1: a read of ids 1025 to 1500 gave it")
    );
    // Past the end: a read up to id 2 that gives id 3.
    let (ids, failure) = read(&page("id >= ?1 AND ?2 >= 0", "ORDER BY id"), &[2, u32::MAX]);
    assert!(ids.is_empty(), "{ids:?}");
    assert_eq!(
        failure.as_deref(),
        Some("files row 3: a read of ids 0 to 2 gave it")
    );
    // Backward, and a row twice: not after the row before.
    let (ids, failure) = read(
        &page("id BETWEEN ?1 AND ?2", "ORDER BY id DESC"),
        &[u32::MAX],
    );
    assert!(ids.is_empty(), "{ids:?}");
    assert_eq!(
        failure.as_deref(),
        Some("files row 1499: a read in id order gave it after row 1500")
    );
    let twice = format!(
        "{columns} WHERE id BETWEEN ?1 AND ?2 UNION ALL {columns} WHERE id = ?1 + 1 \
         ORDER BY 1 LIMIT 1024"
    );
    let (ids, failure) = read(&twice, &[u32::MAX]);
    assert!(ids.is_empty(), "{ids:?}");
    assert_eq!(
        failure.as_deref(),
        Some("files row 1: a read in id order gave it after row 1")
    );
}

/// P5-CORE-33: a diff of two saved scans of a tree as deep as the bench
/// tree T2, each opened with the least budget a file earns (2^20 steps a
/// run, the figures of a file whose blocks hold a few pages), answers as it
/// does with the budget the file's pages earn: each block and entry the walk
/// reads is a run of its own, so the budget holds each, while the walk's
/// runs together take more than one would be allowed.
#[test]
fn p5_core_33_a_diff_reads_every_block_within_the_step_budget() {
    use std::sync::atomic::Ordering::Relaxed;
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let tree = |grown: u64| {
        let mut tree = MemProvider::new("/t");
        for top in 0..60u64 {
            let mut at = format!("d{top:02}");
            for level in 0..8u64 {
                for f in 0..150u64 {
                    let size = top * 1_000 + level * 150 + f;
                    let size = if f == 7 { size + grown } else { size };
                    tree.file(format!("{at}/f{f:03}"), size);
                }
                at = format!("{at}/l{level}");
            }
        }
        tree
    };
    let old = small_index(&dir, &tree(0), "000000000001", 0);
    let new = small_index(&dir, &tree(1 << 20), "000000000002", DAY);
    let q = query::DiffQuery {
        min_delta: 1,
        depth: None,
        size: query::SizeKind::Apparent,
        limit: Some(25),
    };
    let answer = |old: &Index, new: &Index| {
        let (page, totals) = query::diff(&Subtree::new(old, 0), &Subtree::new(new, 0), &q);
        assert!(old.failure().is_none(), "{:?}", old.failure());
        assert!(new.failure().is_none(), "{:?}", new.failure());
        (json(page.entries), json(totals))
    };
    let earned = answer(&Index::open(&old).unwrap(), &Index::open(&new).unwrap());
    assert_eq!(earned.1["changed_count"], 480, "{}", earned.1);
    let least = Figures::new(1, Some(0));
    let (old_least, new_least) = (
        Index::open_on(&old, Some(&least)).unwrap(),
        Index::open_on(&new, Some(&least)).unwrap(),
    );
    assert_eq!(old_least.budget.limit.load(Relaxed), 1 << 20);
    assert_eq!(answer(&old_least, &new_least), earned);
    for index in [&old_least, &new_least] {
        assert!(
            index.budget.steps.load(Relaxed) > 1 << 20,
            "the walk's runs together take more than one run may: {}",
            index.budget.steps.load(Relaxed)
        );
    }
}

/// P5-CORE-33: a directory's files that run on past the end of a block
/// (256 ids) take their depth from it, though its row lies in the block
/// before: every node of the index, read in id order as a walk reads it,
/// is the arena's.
#[test]
fn p5_core_33_a_blocks_files_take_their_depth_from_a_directory_before_it() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    for f in 0..700u64 {
        tree.file(format!("a/b/f{f:03}"), f);
    }
    for f in 0..300u64 {
        tree.file(format!("a/b/c/d/g{f:03}"), f);
    }
    tree.file("z", 1);
    let file = small_index(&dir, &tree, "000000000001", 0);
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, Path::new("/t"), &WalkOptions::default(), |e| {
        arena.push(e).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let arena_view = ArenaView::new(&arena, &rollup, PathBuf::from("/t"));
    let index = Index::open(&file).unwrap();
    // The files of a/b (id 3) fill ids 4 to 703: past the first block,
    // whose last id is 255, and the second, and into the third.
    assert_eq!(index.node(3).files_end, 703);
    assert_same_views(&arena_view, &index);
    assert_eq!(index.node(256).depth, 3);
    assert_eq!(index.node(703).depth, 3);
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

/// P5-CORE-33: a paged read of a subtree's directories whose first page
/// (1,024 rows) ends at the id just before the subtree's last reads that
/// last directory too.
#[test]
fn p5_core_33_dirs_in_reads_the_last_directory_after_a_full_page() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    for d in 0..1_024u64 {
        tree.dir(format!("d{d:04}"));
    }
    let index = Index::open(&small_index(&dir, &tree, "000000000001", 0)).unwrap();
    let last = index.node(0).last_id;
    assert_eq!(last, 1_024);
    let ids: Vec<u32> = index.dirs_in(0, last).map(|row| row.id).collect();
    assert!(index.failure().is_none(), "{:?}", index.failure());
    assert_eq!(ids, (0..=last).collect::<Vec<u32>>());
}

/// P5-CORE-33: a paged read of a subtree's files by name whose first page
/// (1,024 rows) ends at the id just before the subtree's last, a file of
/// those names, reads that last file too.
#[test]
fn p5_core_33_files_named_reads_the_last_file_after_a_full_page() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    for d in 0..5u64 {
        for f in 0..205u64 {
            tree.file(format!("d{d}/n{f:03}"), 1);
        }
    }
    let index = Index::open(&small_index(&dir, &tree, "000000000001", 0)).unwrap();
    let last = index.node(0).last_id;
    assert_eq!(last, 1_030);
    let names: Vec<String> = (0..205).map(|f| format!("n{f:03}")).collect();
    let names: Vec<&[u8]> = names.iter().map(String::as_bytes).collect();
    let rows: Vec<u32> = index
        .files_named(0, last, &names)
        .unwrap()
        .map(|row| row.id)
        .collect();
    assert!(index.failure().is_none(), "{:?}", index.failure());
    assert_eq!(rows.len(), 1_025);
    assert_eq!(rows[1_023], last - 1);
    assert_eq!(rows.last(), Some(&last));
}

/// P5-CORE-33: a block's files read apart from `dirs` take every column
/// an entry read alone takes, in its place, but their parent's depth.
#[test]
fn p5_core_33_b_a_blocks_file_columns_are_an_entrys_but_the_depth() {
    let columns = |list: &str| -> Vec<String> {
        list.split(',')
            .map(|column| column.trim().to_owned())
            .collect()
    };
    let alone = columns(super::FILE_COLUMNS);
    let block = columns(super::BLOCK_FILE_COLUMNS);
    assert_eq!(alone.len(), block.len());
    for (n, (alone, block)) in alone.iter().zip(&block).enumerate() {
        if n == 13 {
            assert_eq!((alone.as_str(), block.as_str()), ("d.depth", "NULL"));
        } else {
            assert_eq!(alone, block, "column {n}");
        }
    }
}

/// P5-CORE-33: a block whose files take their parent's depth from a row
/// before the block, its depth damaged, is refused as a read of one of
/// those files alone refuses it, with the same message: the block's files
/// are read again, each joined to its parent's row.
#[test]
fn p5_core_33_b_a_damaged_depth_before_the_block_is_refused_as_an_entry_alone_is() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    for f in 0..300u64 {
        tree.file(format!("a/b/f{f:03}"), f);
    }
    let file = small_index(&dir, &tree, "000000000001", 0);
    let db = Connection::open(&file).unwrap();
    db.execute_batch("UPDATE dirs SET depth = -1 WHERE id = 2")
        .unwrap();
    drop(db);
    let index = Index::open(&file).unwrap();
    // a/b (id 2) holds ids 3 to 302: the second block's files are its.
    assert_eq!(index.len(), 303);
    let alone = index.read_one(300, None).unwrap_err().to_string();
    assert!(alone.contains("13"), "the joined column's: {alone}");
    let block = index.read_block(256, None).unwrap_err().to_string();
    assert_eq!(block, alone);
    let mut held = super::Held::default();
    let block = index
        .read_block(256, Some(&mut held))
        .unwrap_err()
        .to_string();
    assert_eq!(block, alone);
}

/// P5-CORE-33: a file whose `parent_id` is not below its own id (itself,
/// a file after it, a directory after it in its block or in a later one,
/// an id past every entry), in a block whose files are read apart from
/// `dirs`, is refused as a read of it alone refuses it, with the same
/// message: the parent a read apart takes from the row is held to the
/// layout as the joined read's is.
#[test]
fn p5_core_33_b_a_parent_not_below_its_file_is_refused_in_a_block_read_apart() {
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let mut tree = MemProvider::new("/t");
    for f in 0..300u64 {
        tree.file(format!("a/b/f{f:03}"), f);
    }
    tree.file("c/g", 1);
    // The root is 0, a 1, a/b 2, a/b's files 3 to 302, c 303 and c/g 304:
    // block 0 holds a/b and the files whose depth comes from it in the
    // block, block 256 the files whose parent lies before it, and c.
    let cases: [(u32, i64); 7] = [
        (10, 10),
        (10, 11),
        (10, 303),
        (300, 300),
        (300, 302),
        (300, 303),
        (300, i64::from(u32::MAX)),
    ];
    for (n, (id, parent)) in cases.into_iter().enumerate() {
        let file = small_index(&dir, &tree, &format!("{:012}", n + 1), 0);
        let db = Connection::open(&file).unwrap();
        db.execute(
            "UPDATE files SET parent_id = ?1 WHERE id = ?2",
            (parent, id),
        )
        .unwrap();
        drop(db);
        let index = Index::open(&file).unwrap();
        assert_eq!(index.len(), 305);
        let start = id / 256 * 256;
        let alone = index.read_one(id, None).unwrap_err().to_string();
        assert!(
            alone.contains(&format!(
                "files row {id}: its parent_id {parent} is not below"
            )),
            "{alone}"
        );
        let block = index.read_block(start, None).unwrap_err().to_string();
        assert_eq!(block, alone, "parent {parent} of {id}");
        let mut held = super::Held::default();
        let block = index
            .read_block(start, Some(&mut held))
            .unwrap_err()
            .to_string();
        assert_eq!(block, alone, "parent {parent} of {id}, held");
    }
}

/// P5-CORE-33: a `files` row's kind, read without a copy of its text,
/// reads as its text names it, and a value that is not text, or not
/// UTF-8, fails with the error a `String`'s read of it gives.
#[test]
fn p5_core_33_c_a_kind_reads_as_its_text_and_fails_as_a_strings_read() {
    use super::KindText;
    let db = Connection::open_in_memory().unwrap();
    let read = |sql: &str| {
        db.query_row(&format!("SELECT {sql} AS kind"), [], |row| {
            Ok((row.get::<_, KindText>(0), row.get::<_, String>(0)))
        })
        .unwrap()
    };
    for (sql, kind) in [
        ("'file'", KindText::File),
        ("'symlink'", KindText::Symlink),
        ("'dir'", KindText::Dir),
        ("'fifo'", KindText::Other),
        ("''", KindText::Other),
        ("'File'", KindText::Other),
    ] {
        assert_eq!(read(sql).0.unwrap(), kind, "{sql}");
    }
    for sql in ["7", "1.5", "NULL", "x'66696c65'", "CAST(x'ff' AS TEXT)"] {
        let (kind, text) = read(sql);
        assert_eq!(
            kind.unwrap_err().to_string(),
            text.unwrap_err().to_string(),
            "{sql}"
        );
    }
}
