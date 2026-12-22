//! P2-QRY-07: the `query --sql` sandbox on an index written from a tree in
//! memory. Every test here runs it, so the process's `SQLite` heap limit
//! (256 MiB, set by the sandbox) binds this test binary alone.
//!
//! P5-CORE-16: each limit refused as one and named as itself, and no
//! parameter but `:root_id` and `:root_last`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use duscope_core::CoreError;
use duscope_core::arena::Arena;
use duscope_core::envelope::SqlValue;
use duscope_core::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use duscope_core::query::sql::{DEFAULT_TIMEOUT, MAX_ROWS};
use duscope_core::query::{SqlQuery, TreeView, sql};
use duscope_core::rollup::roll_up;
use duscope_testkit::TestEnv;
use duscope_walk::{Attrs, MemProvider, WalkOptions, walk_with};
use rusqlite::ErrorCode;
use rusqlite::limits::Limit;

fn meta(root: &Path) -> ScanMeta {
    ScanMeta {
        scan_id: ScanId::new(b"sql", 1, [0; 8]),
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

/// An index of /r: a/ with 40 files of 1..=40 KiB, b/c/w.txt, and a file
/// whose name is not UTF-8.
fn index(env: &TestEnv) -> PathBuf {
    let mut tree = MemProvider::new("/r");
    for n in 1..=40u64 {
        tree.file(format!("a/f{n:02}.bin"), n << 10);
    }
    tree.file("b/c/w.txt", 10);
    tree.file(Path::new(OsStr::from_bytes(b"b/\xff.bin")), 7);
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, tree.root_path(), &WalkOptions::default(), |e| {
        arena.push(e).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let meta = meta(tree.root_path());
    let dir = env.tmp_dir();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    index_path(&dir, &meta.scan_id)
}

fn query(sql: &str) -> SqlQuery<'_> {
    SqlQuery {
        sql,
        max_rows: MAX_ROWS,
        timeout: DEFAULT_TIMEOUT,
        root_id: 0,
    }
}

fn ints(rows: &[Vec<SqlValue>]) -> Vec<i64> {
    rows.iter()
        .map(|row| match row[0] {
            SqlValue::Integer(n) => n,
            ref other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn p2_qry_07_a_statement_without_a_limit_returns_25_rows() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    let all = "SELECT apparent FROM files WHERE apparent >= 1024 ORDER BY apparent";
    let got = sql(&index, &query(all)).unwrap();
    assert_eq!(got.columns, ["apparent"]);
    assert_eq!(got.row_count, 25);
    assert!(got.truncated);
    assert_eq!(
        ints(&got.rows),
        (1..=25).map(|n| n << 10).collect::<Vec<_>>()
    );
    // A LIMIT of its own stands, up to --max-rows.
    let limited = format!("{all} LIMIT 30");
    let got = sql(&index, &query(&limited)).unwrap();
    assert_eq!((got.row_count, got.truncated), (30, false));
    let q = SqlQuery {
        max_rows: 10,
        ..query(&limited)
    };
    let got = sql(&index, &q).unwrap();
    assert_eq!((got.row_count, got.truncated), (10, true));
    // Below 25, --max-rows bounds a statement without a LIMIT too.
    let q = SqlQuery {
        max_rows: 10,
        ..query(all)
    };
    assert_eq!(sql(&index, &q).unwrap().row_count, 10);
    // Every row there is, and no more: not truncated.
    let got = sql(&index, &query(&format!("{all} LIMIT 40"))).unwrap();
    assert_eq!((got.row_count, got.truncated), (40, false));
    // A LIMIT inside parentheses is the subquery's, not the statement's.
    let inner = "SELECT apparent FROM (SELECT apparent FROM files LIMIT 100)";
    assert_eq!(sql(&index, &query(inner)).unwrap().row_count, 25);
    // A trailing semicolon and comment.
    let tail = format!("{all} LIMIT 3; -- three");
    assert_eq!(sql(&index, &query(&tail)).unwrap().row_count, 3);
}

#[test]
fn p2_qry_07_values_keep_their_types_and_blobs_are_bytes() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    let got = sql(
        &index,
        &query(
            "SELECT name, CAST(name AS TEXT), 1.5, NULL FROM files \
             WHERE CAST(name AS TEXT) = 'w.txt'",
        ),
    )
    .unwrap();
    assert_eq!(
        got.rows,
        [vec![
            SqlValue::Bytes(b"w.txt".to_vec()),
            SqlValue::Text("w.txt".to_owned()),
            SqlValue::Real(1.5),
            SqlValue::Null,
        ]]
    );
    let json = serde_json::to_value(&got).unwrap();
    assert_eq!(
        json["rows"][0][0],
        serde_json::json!({"$bytes": "dy50eHQ="})
    );
    assert_eq!(json["rows"][0][1], "w.txt");
    assert_eq!(json["row_count"], 1);
    // Text that is not UTF-8 is bytes too.
    let got = sql(
        &index,
        &query("SELECT CAST(name AS TEXT) FROM files WHERE apparent = 7"),
    )
    .unwrap();
    assert_eq!(got.rows, [vec![SqlValue::Bytes(b"\xff.bin".to_vec())]]);
}

#[test]
fn p2_qry_07_path_under_and_human_size() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    let w = index.lookup([&b"b"[..], b"c", b"w.txt"]).unwrap();
    let c = index.lookup([&b"b"[..], b"c"]).unwrap();
    let a = index.lookup([&b"a"[..]]).unwrap();
    let got = sql(
        &index,
        &query(&format!(
            "SELECT path({w}), path(0), under({w}, {c}), under({w}, {a}), \
             human_size(1536), human_size(-1536), human_size(999), path(99999), under({w}, 99999), \
             human_size(1536.4), human_size('1536')"
        )),
    )
    .unwrap();
    assert_eq!(
        got.rows,
        [vec![
            SqlValue::Text("/r/b/c/w.txt".to_owned()),
            SqlValue::Text("/r".to_owned()),
            SqlValue::Integer(1),
            SqlValue::Integer(0),
            SqlValue::Text("1.5 KiB".to_owned()),
            SqlValue::Text("-1.5 KiB".to_owned()),
            SqlValue::Text("999 B".to_owned()),
            SqlValue::Null,
            SqlValue::Null,
            SqlValue::Text("1.5 KiB".to_owned()),
            SqlValue::Null,
        ]]
    );
    // An average is a size too.
    let got = sql(
        &index,
        &query("SELECT human_size(avg(apparent)) FROM files WHERE apparent >= 1024"),
    )
    .unwrap();
    assert_eq!(got.rows, [vec![SqlValue::Text("20.5 KiB".to_owned())]]);
    // A path that is not UTF-8 is bytes.
    let got = sql(
        &index,
        &query("SELECT path(id) FROM files WHERE apparent = 7"),
    )
    .unwrap();
    assert_eq!(got.rows, [vec![SqlValue::Bytes(b"/r/b/\xff.bin".to_vec())]]);
    // :root_id and :root_last name the entry asked about.
    let q = SqlQuery {
        root_id: c,
        ..query(
            "SELECT :root_id, :root_last, count(*) FROM files WHERE id BETWEEN :root_id AND :root_last",
        )
    };
    let got = sql(&index, &q).unwrap();
    let last = i64::from(index.node(c).last_id);
    assert_eq!(
        got.rows,
        [vec![
            SqlValue::Integer(i64::from(c)),
            SqlValue::Integer(last),
            SqlValue::Integer(1),
        ]]
    );
}

/// Which error a statement gets.
#[derive(Debug, PartialEq)]
enum Refusal {
    Denied,
    Timeout,
    Invalid,
}

fn refusal(index: &Index, statement: &str, timeout: Duration) -> Refusal {
    let q = SqlQuery {
        timeout,
        ..query(statement)
    };
    match sql(index, &q) {
        Err(CoreError::SqlDenied(_)) => Refusal::Denied,
        Err(CoreError::SqlTimeout(_)) => Refusal::Timeout,
        Err(CoreError::SqlInvalid(_)) => Refusal::Invalid,
        other => panic!("{statement}: {other:?}"),
    }
}

#[test]
fn p2_qry_07_adversarial_statements_are_refused_with_their_codes() {
    let env = TestEnv::new();
    let file = index(&env);
    let before = fs::read(&file).unwrap();
    let index = Index::open(&file).unwrap();
    let deep = format!("SELECT {}1{}", "abs(".repeat(150), ")".repeat(150));
    let wide = format!("SELECT {}", vec!["1"; 150].join(", "));
    let compound = vec!["SELECT 1"; 30].join(" UNION ALL ");
    let nested = format!(
        "SELECT * FROM {}files{}",
        "(SELECT * FROM ".repeat(500),
        ")".repeat(500)
    );
    let cases: &[(&str, Refusal)] = &[
        ("PRAGMA table_info(files)", Refusal::Denied),
        ("PRAGMA writable_schema = 1", Refusal::Denied),
        ("PRAGMA query_only = 0", Refusal::Denied),
        ("SELECT * FROM pragma_table_info('files')", Refusal::Denied),
        ("ATTACH '/tmp/duscope-attach.db' AS other", Refusal::Denied),
        ("DETACH main", Refusal::Denied),
        ("SELECT load_extension('/tmp/x')", Refusal::Denied),
        ("SELECT readfile('/etc/passwd')", Refusal::Denied),
        ("SELECT writefile('/tmp/x', 'y')", Refusal::Denied),
        ("SELECT random()", Refusal::Denied),
        ("SELECT randomblob(8)", Refusal::Denied),
        ("SELECT zeroblob(8)", Refusal::Denied),
        ("SELECT row_number() OVER () FROM files", Refusal::Denied),
        ("INSERT INTO files (id) VALUES (999999)", Refusal::Denied),
        ("UPDATE dirs SET name = x'00'", Refusal::Denied),
        ("DELETE FROM files", Refusal::Denied),
        ("DROP TABLE files", Refusal::Denied),
        ("CREATE TABLE t (x)", Refusal::Denied),
        ("CREATE TEMP TABLE t (x)", Refusal::Denied),
        ("CREATE TEMP VIEW v AS SELECT 1", Refusal::Denied),
        ("ALTER TABLE files RENAME TO f", Refusal::Denied),
        ("VACUUM", Refusal::Denied),
        ("VACUUM INTO '/tmp/duscope-vacuum.db'", Refusal::Denied),
        ("ANALYZE", Refusal::Denied),
        ("REINDEX", Refusal::Denied),
        ("BEGIN", Refusal::Denied),
        ("SAVEPOINT s", Refusal::Denied),
        ("SELECT * FROM sqlite_master", Refusal::Denied),
        ("SELECT count(*) FROM json_each('[1, 2]')", Refusal::Denied),
        ("SELECT count(*) FROM pragma_module_list", Refusal::Denied),
        ("SELECT count(*) FROM sqlite_schema", Refusal::Denied),
        ("SELECT name FROM temp.sqlite_master", Refusal::Denied),
        (
            "WITH t AS (SELECT sql FROM sqlite_master) SELECT * FROM t",
            Refusal::Denied,
        ),
        ("SELECT 1; SELECT 2", Refusal::Denied),
        ("SELECT 1; DROP TABLE files", Refusal::Denied),
        ("SELECT printf('%.*c', 2000000, 'x')", Refusal::Denied),
        (&deep, Refusal::Denied),
        (&wide, Refusal::Denied),
        (&compound, Refusal::Denied),
        (&nested, Refusal::Denied),
        ("SELEC 1", Refusal::Invalid),
        ("SELECT * FROM nowhere", Refusal::Invalid),
        ("SELECT nothing FROM files", Refusal::Invalid),
        ("", Refusal::Invalid),
        ("-- a comment alone", Refusal::Invalid),
    ];
    for (statement, expected) in cases {
        assert_eq!(
            &refusal(&index, statement, DEFAULT_TIMEOUT),
            expected,
            "{statement}"
        );
    }
    // A CTE bomb and a cross join run to the deadline.
    for statement in [
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c",
        "SELECT count(*) FROM files a, files b, files c, files d, files e, files f",
    ] {
        let started = Instant::now();
        assert_eq!(
            refusal(&index, statement, Duration::from_secs(1)),
            Refusal::Timeout,
            "{statement}"
        );
        assert!(started.elapsed() < Duration::from_secs(3), "{statement}");
    }
    // One that outgrows the heap limit before the deadline.
    let distinct = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) \
                    SELECT DISTINCT printf('%.400c%d', 'x', x) FROM c LIMIT 1 OFFSET 100000000";
    assert_eq!(
        refusal(&index, distinct, Duration::from_secs(60)),
        Refusal::Denied
    );
    // Nothing was written, and no file appeared beside the index.
    assert_eq!(fs::read(&file).unwrap(), before);
    let beside: Vec<_> = fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(beside.len(), 1, "{beside:?}");
}

#[test]
fn p2_qry_07_common_table_expressions_joins_and_counts_read_the_tables() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    for (statement, expected) in [
        ("SELECT count(*) FROM files", 42),
        ("SELECT count(*) FROM FILES", 42),
        (
            "WITH t AS (SELECT id FROM files) SELECT count(*) FROM t",
            42,
        ),
        // A common table expression may take a table's name.
        (
            "WITH dirs AS (SELECT id FROM files) SELECT count(*) FROM dirs",
            42,
        ),
        (
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 5) \
             SELECT count(*) FROM n",
            5,
        ),
        (
            "SELECT count(*) FROM files f JOIN dirs d ON f.parent_id = d.id \
             WHERE CAST(d.name AS TEXT) = 'a'",
            40,
        ),
        (
            "SELECT count(*) FROM files a, files b WHERE a.id = b.id",
            42,
        ),
        // A comment SQLite ends at the end of the input.
        ("SELECT count(*) FROM files /* to the end", 42),
        ("SELECT count(*) FROM files -- to the end", 42),
    ] {
        let got = sql(&index, &query(statement)).unwrap();
        assert_eq!(ints(&got.rows), [expected], "{statement}");
    }
}

#[test]
fn p2_qry_07_columns_keep_the_names_the_statement_gives() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    let got = sql(
        &index,
        &query(
            "SELECT d.id, f.id, 2 AS x, 3 AS x FROM dirs d \
             JOIN files f ON f.parent_id = d.id LIMIT 1",
        ),
    )
    .unwrap();
    assert_eq!(got.columns, ["id", "id", "x", "x"]);
    assert_eq!(got.rows[0].len(), 4);
}

#[test]
fn p2_qry_07_a_hostile_index_cannot_reach_past_its_tables() {
    let env = TestEnv::new();
    let file = index(&env);
    let hostile = file.with_file_name("hostile.db");
    fs::copy(&file, &hostile).unwrap();
    let db = rusqlite::Connection::open(&hostile).unwrap();
    db.execute_batch(
        "CREATE TABLE secrets (x); INSERT INTO secrets VALUES ('s');
         CREATE VIEW peek AS SELECT sql FROM sqlite_master;
         CREATE VIEW files_too AS SELECT * FROM files;",
    )
    .unwrap();
    drop(db);
    let index = Index::open(&hostile).unwrap();
    for statement in [
        "SELECT * FROM secrets",
        "SELECT count(*) FROM secrets",
        "SELECT * FROM peek",
        "SELECT count(*) FROM files_too",
    ] {
        assert!(sql(&index, &query(statement)).is_err(), "{statement}");
    }
}

/// In an MCP tool call confined to roots, a statement reads no
/// `scan_meta`: its options name the files a scan read excludes from, and
/// its `root_as_given` the root as typed, either of which may lie outside
/// the roots. From a shell, and in a call whose roots include `/`, alone or
/// beside another, it reads it as before.
#[test]
fn p5_sec_13_a_call_confined_to_roots_reads_no_scan_meta() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    let reads = [
        "SELECT value FROM scan_meta WHERE key = 'options'",
        "SELECT * FROM scan_meta",
        "SELECT count(*) FROM scan_meta",
        "SELECT count(*) FROM SCAN_META",
        "WITH m AS (SELECT * FROM scan_meta) SELECT count(*) FROM m",
        "SELECT (SELECT value FROM scan_meta LIMIT 1) FROM files LIMIT 1",
        "SELECT name FROM files UNION ALL SELECT value FROM scan_meta",
    ];
    let in_a_call = |roots: &[PathBuf], statement: &str| {
        duscope_core::live::checked(|| {
            duscope_core::live::confine(roots);
            sql(&index, &query(statement))
        })
    };
    let confined = [PathBuf::from("/r")];
    for statement in reads {
        match in_a_call(&confined, statement) {
            Err(CoreError::SqlDenied(message)) => assert_eq!(
                message,
                "query reads no scan_meta in an MCP tool call: its options and root_as_given \
                 may name files and places outside the server's roots",
                "{statement}"
            ),
            other => panic!("{statement}: {other:?}"),
        }
        assert!(sql(&index, &query(statement)).is_ok(), "{statement}");
        let everything = [PathBuf::from("/")];
        assert!(in_a_call(&everything, statement).is_ok(), "{statement}");
        let beside = [PathBuf::from("/"), PathBuf::from("/r")];
        assert!(in_a_call(&beside, statement).is_ok(), "{statement}");
    }
    // The other tables a call reads as before.
    let got = in_a_call(&confined, "SELECT count(*) FROM files").unwrap();
    assert_eq!(ints(&got.rows), [42]);
}

#[test]
fn p5_core_14_any_number_of_statements_is_refused_as_two_are() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    // The last two, up to the 100,000 bytes a statement may have.
    for (statement, count) in [("SELECT 1;", 2), ("SELECT 1;", 11_000), ("VACUUM;", 14_285)] {
        assert_eq!(
            refusal(&index, &statement.repeat(count), DEFAULT_TIMEOUT),
            Refusal::Denied,
            "{count} of {statement}"
        );
    }
    // One, whatever blanks, comments and semicolons end it.
    let ended = format!("SELECT 7{} -- done\n/* ; */ ;", ";".repeat(2_000));
    assert_eq!(ints(&sql(&index, &query(&ended)).unwrap().rows), [7]);
}

/// The message of the statement's `sql_denied`.
fn denied(index: &Index, statement: &str) -> String {
    match sql(index, &query(statement)) {
        Err(CoreError::SqlDenied(message)) => message,
        other => panic!("{}: {other:?}", &statement[..statement.len().min(80)]),
    }
}

/// The message of the statement's usage error.
fn invalid(index: &Index, statement: &str) -> String {
    match sql(index, &query(statement)) {
        Err(CoreError::SqlInvalid(message)) => message,
        other => panic!("{}: {other:?}", &statement[..statement.len().min(80)]),
    }
}

#[test]
fn p5_core_16_a_statement_is_held_to_its_own_100000_bytes() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    let padded = |head: &str, len: usize| {
        let statement = format!("{head} -- {}", "x".repeat(len - head.len() - 4));
        assert_eq!(statement.len(), len);
        statement
    };
    // To its last byte, without a LIMIT of its own and with one, which the
    // wrapper writes longest (`LIMIT 10001`): its bytes are not the
    // statement's.
    for statement in [
        padded("SELECT 7", 99_970),
        padded("SELECT 7", 99_999),
        padded("SELECT 7", 100_000),
        padded("SELECT 7 LIMIT 1", 100_000),
    ] {
        let got = sql(&index, &query(&statement)).unwrap();
        assert_eq!(ints(&got.rows), [7], "{}", &statement[..20]);
    }
    // A byte more is the statement's length, not a value's.
    assert_eq!(
        denied(&index, &padded("SELECT 7", 100_001)),
        "the statement passed the 100000 bytes query allows"
    );
    assert_eq!(
        denied(&index, "SELECT printf('%.*c', 2000000, 'x')"),
        VALUE_OR_ROW
    );
}

/// `sql_denied`'s words for a value, or a row `SQLite` sorts or stores,
/// past 1,000,000 bytes: `SQLite` says the same of both.
const VALUE_OR_ROW: &str = "a value, or a row that SQLite sorts or stores, its sort key counted, \
                            passed the 1000000 bytes query allows";

/// Two values of 600,000 bytes each are answered as a row, which `SQLite`
/// writes nowhere. Written to be sorted or stored, the row is held to the
/// value's 1,000,000 bytes, with the few `SQLite` adds and the key it sorts
/// by, which repeats a column the row is sorted by; past them, it is
/// refused in words that name it.
#[test]
fn p5_core_16_a_row_sqlite_sorts_or_stores_is_held_to_1000000_bytes() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    let two = |bytes: usize| {
        format!("SELECT printf('%.*c', {bytes}, 'x') AS a, printf('%.*c', {bytes}, 'y') AS b")
    };
    let answer = |statement: &str| match sql(&index, &query(statement)) {
        Ok(got) => Ok(got.row_count),
        Err(CoreError::SqlDenied(message)) => Err(message),
        Err(e) => panic!("{statement:.60}: {e:?}"),
    };
    assert_eq!(
        answer(&format!("SELECT a, b FROM ({})", two(600_000))),
        Ok(1)
    );
    let stored = |row: &str| {
        [
            format!("SELECT a, b FROM ({row}) ORDER BY length(a)"),
            format!("SELECT a, b, count(*) FROM ({row}) GROUP BY a, b"),
            format!("SELECT DISTINCT a, b FROM ({row})"),
            format!("SELECT a, b FROM ({row}) UNION SELECT a, b FROM ({row})"),
            format!("WITH t AS MATERIALIZED ({row}) SELECT a, b FROM t"),
        ]
    };
    for (bytes, held) in [(490_000, true), (500_000, false), (600_000, false)] {
        for statement in stored(&two(bytes)) {
            let expected = if held {
                Ok(1)
            } else {
                Err(VALUE_OR_ROW.to_owned())
            };
            assert_eq!(answer(&statement), expected, "{bytes}: {statement:.60}");
        }
    }
    // Sorted by one of its values, the row holds it twice.
    for (bytes, held) in [(300_000, true), (340_000, false)] {
        let statement = format!("SELECT a, b FROM ({}) ORDER BY a", two(bytes));
        let expected = if held {
            Ok(1)
        } else {
            Err(VALUE_OR_ROW.to_owned())
        };
        assert_eq!(answer(&statement), expected, "{bytes}");
    }
}

#[test]
fn p5_core_16_each_limit_is_refused_as_a_limit_and_named() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    let list = |item: &str, n: usize| vec![item; n].join(", ");
    // Each common table expression names the one before twice.
    let doubling = (1..=6).fold("WITH a0(x) AS (SELECT 1)".to_owned(), |with, n| {
        format!(
            "{with}, a{n}(x) AS (SELECT p.x FROM a{m} p, a{m} q)",
            m = n - 1
        )
    }) + " SELECT count(*) FROM a6";
    let pattern = "a LIKE or GLOB pattern passed the 1000 bytes query allows";
    let cases = [
        // The sandbox's limits.
        (
            format!("SELECT {}", list("1", 101)),
            "too many columns in result set",
        ),
        (
            format!("SELECT id FROM files ORDER BY {}", list("id", 101)),
            "too many terms in ORDER BY clause",
        ),
        (
            format!("SELECT count(*) FROM files GROUP BY {}", list("id", 101)),
            "too many terms in GROUP BY clause",
        ),
        (
            vec!["SELECT 1"; 21].join(" UNION ALL "),
            "too many terms in compound SELECT",
        ),
        (
            format!("SELECT max({})", list("1", 33)),
            "too many arguments on function max",
        ),
        (
            format!("SELECT {}1{}", "abs(".repeat(101), ")".repeat(101)),
            "Expression tree is too large (maximum depth 100)",
        ),
        (doubling, "VIEWs and/or subqueries nested too deep"),
        (
            "SELECT 'a' LIKE printf('%.*c', 1001, '%')".to_owned(),
            pattern,
        ),
        (
            "SELECT 'a' GLOB printf('%.*c', 1001, '*')".to_owned(),
            pattern,
        ),
        // SQLite's own.
        (
            format!("SELECT {}1{}", "(".repeat(5_000), ")".repeat(5_000)),
            "Recursion limit",
        ),
        (
            format!("SELECT count(*) FROM {}", list("files", 65)),
            "at most 64 tables in a join",
        ),
        (
            format!("SELECT count(*) FROM {}", list("(SELECT 1)", 201)),
            "too many FROM clause terms, max: 200",
        ),
    ];
    for (statement, message) in &cases {
        assert_eq!(denied(&index, statement), *message);
    }
    // At each of the sandbox's, the statement runs.
    for statement in [
        format!("SELECT {}", list("1", 100)),
        format!("SELECT id FROM files ORDER BY {}", list("id", 100)),
        vec!["SELECT 1"; 20].join(" UNION ALL "),
        format!("SELECT max({})", list("1", 32)),
        "SELECT 'a' LIKE printf('%.*c', 1000, '%')".to_owned(),
    ] {
        assert!(
            sql(&index, &query(&statement)).is_ok(),
            "{}",
            &statement[..40]
        );
    }
}

/// Three compound terms of 100 columns, each `x+x+…`, with `additions`
/// additions spread over the 300 columns one by one: about 2 ×
/// `additions` instructions of `SQLite`'s program, 2 more for each.
fn program(additions: usize) -> String {
    let terms: Vec<String> = (0..3)
        .map(|term| {
            let columns: Vec<String> = (0..100)
                .map(|column| {
                    let more = usize::from(term * 100 + column < additions % 300);
                    format!("x{}", "+x".repeat(additions / 300 + more))
                })
                .collect();
            format!("SELECT {} FROM t", columns.join(", "))
        })
        .collect();
    format!(
        "WITH t(x) AS (SELECT id FROM files) {}",
        terms.join(" UNION ALL ")
    )
}

/// The statement as the sandbox runs it, with the limit of rows it gives
/// a statement without a `LIMIT` of its own.
fn wrapped(statement: &str) -> String {
    format!("SELECT * FROM (\n{statement}\n) LIMIT 26")
}

/// The instructions of `statement`'s program, as `EXPLAIN` lists them on
/// `db`, where no limit stops it.
fn instructions(db: &rusqlite::Connection, statement: &str) -> usize {
    let mut stmt = db.prepare(&format!("EXPLAIN {statement}")).unwrap();
    stmt.query_map([], |_| Ok(())).unwrap().count()
}

/// `sql_denied`'s words for a statement `SQLite` ran out of room compiling.
const COMPILING: &str = "the statement compiles to a longer program, or takes more memory to \
                         compile, than query allows";

/// `SQLite`'s limit is 50,000 instructions, which it reaches by doubling
/// the program's room. This statement's many terms take the connection's
/// lookaside as it is parsed, so its program's room starts on the heap and
/// about 43,000 instructions hold: 42,000 run and 45,000 do not. A
/// statement of a few dozen terms may start in a lookaside slot, and be
/// held to less (the sandbox's `LIMITS`).
#[test]
fn p5_core_16_a_program_past_its_limit_is_not_told_it_needed_memory() {
    let env = TestEnv::new();
    let file = index(&env);
    let index = Index::open(&file).unwrap();
    let plain = rusqlite::Connection::open(&file).unwrap();
    let runs = program(300 * 69);
    let refused = program(300 * 73);
    let small = instructions(&plain, &wrapped(&runs));
    let large = instructions(&plain, &wrapped(&refused));
    assert!((42_000..=42_600).contains(&small), "{small}");
    assert!((44_000..=45_000).contains(&large), "{large}");
    assert!(runs.len() < 100_000 && refused.len() < 100_000);
    assert_eq!(sql(&index, &query(&runs)).unwrap().columns.len(), 100);
    assert_eq!(denied(&index, &refused), COMPILING);
}

/// A statement whose program fits the limit alone, and passes it only as
/// the sandbox wraps it (a few instructions more), is refused as compiled,
/// as one past it alone is: the sandbox compiles both. Where the limit
/// falls, which the allocator moves, is found on a connection of the
/// test's own with the sandbox's 50,000, and is about 43,000 for a
/// statement of as many terms as this one.
#[test]
fn p5_core_16_a_program_only_its_wrapper_takes_past_the_limit_is_refused_compiling() {
    let env = TestEnv::new();
    let file = index(&env);
    let index = Index::open(&file).unwrap();
    let plain = rusqlite::Connection::open(&file).unwrap();
    let limited = rusqlite::Connection::open(&file).unwrap();
    limited
        .set_limit(Limit::SQLITE_LIMIT_VDBE_OP, 50_000)
        .unwrap();
    let out_of_room = |statement: &str| match limited.prepare(statement) {
        Ok(_) => false,
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::OutOfMemory => true,
        Err(e) => panic!("{e}"),
    };
    // The fewest additions whose wrapped program is out of room.
    let (mut fits, mut past) = (300 * 60, 300 * 80);
    assert!(!out_of_room(&wrapped(&program(fits))));
    assert!(out_of_room(&wrapped(&program(past))));
    while past - fits > 1 {
        let mid = fits.midpoint(past);
        if out_of_room(&wrapped(&program(mid))) {
            past = mid;
        } else {
            fits = mid;
        }
    }
    let statement = program(past);
    assert!(!out_of_room(&statement), "alone, it fits");
    let held = instructions(&plain, &wrapped(&program(fits)));
    let alone = instructions(&plain, &statement);
    let cut = instructions(&plain, &wrapped(&statement));
    eprintln!("the program's limit: {held} instructions compile, {cut} do not ({alone} alone)");
    assert!(42_000 < held && cut < 45_000, "{held}, {cut}");
    assert_eq!(denied(&index, &statement), COMPILING);
}

#[test]
fn p5_core_16_the_statement_s_own_words_make_no_limit() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    for (statement, message) in [
        (
            "SELECT f.\"too many columns\" FROM files f",
            "no such column: f.too many columns",
        ),
        (
            "SELECT \"Recursion limit\".x FROM files",
            "no such column: Recursion limit.x",
        ),
    ] {
        assert_eq!(invalid(&index, statement), message);
    }
}

#[test]
fn p5_core_16_a_parameter_other_than_root_id_and_root_last_is_refused() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    for (statement, name) in [
        (
            "SELECT count(*) FROM files WHERE under(id, $root_id)",
            "$root_id",
        ),
        (
            "SELECT count(*) FROM files WHERE under(id, @root_id)",
            "@root_id",
        ),
        (
            "SELECT count(*) FROM files WHERE under(id, :ROOT_ID)",
            ":ROOT_ID",
        ),
        ("SELECT :root_id, :root_lst", ":root_lst"),
        ("SELECT ?1", "?1"),
        ("SELECT ?", "?"),
        ("SELECT :root_id, ?", "?"),
        // A number leaves the places before it without names.
        ("SELECT ?7", "?7"),
        ("SELECT ?, ?7", "?7"),
        // SQLite reads these as parameters too.
        ("SELECT #limit AS v FROM files", "#limit"),
        ("SELECT $a(;) AS v", "$a(;)"),
    ] {
        assert_eq!(
            invalid(&index, statement),
            format!("query binds :root_id and :root_last only, and {name} is not one of them"),
            "{statement}"
        );
    }
    // The two, as often as the statement names them.
    let last = i64::from(index.node(0).last_id);
    let got = sql(
        &index,
        &query("SELECT :root_id, :root_last, :root_id + :root_last"),
    )
    .unwrap();
    assert_eq!(
        got.rows,
        [[
            SqlValue::Integer(0),
            SqlValue::Integer(last),
            SqlValue::Integer(last)
        ]]
    );
}

/// `SQLite` gives `?1` the first parameter's place, and names a place by
/// the parameter that takes it first: after `:root_id`, `?1` reads it, and
/// its own name is nowhere in `SQLite`'s list. A `?`, numbered or not, is
/// refused wherever it stands; where `SQLite` reads none, none is refused.
#[test]
fn p5_core_16_a_question_mark_is_refused_wherever_it_stands() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    for (statement, name) in [
        ("SELECT ?1, :root_id", "?1"),
        ("SELECT :root_id, ?1", "?1"),
        ("SELECT ?1, :root_last", "?1"),
        ("SELECT :root_last, ?1", "?1"),
        ("SELECT ?2, :root_id, :root_last", "?2"),
        ("SELECT :root_id, :root_last, ?2", "?2"),
        ("SELECT :root_id, :root_last, ?1 + ?2", "?1"),
        ("SELECT :root_id, ?001", "?001"),
        (
            "SELECT count(*) FROM files WHERE id BETWEEN :root_id AND :root_last \
             AND under(id, ?1)",
            "?1",
        ),
    ] {
        assert_eq!(
            invalid(&index, statement),
            format!("query binds :root_id and :root_last only, and {name} is not one of them"),
            "{statement}"
        );
    }
    for statement in [
        "SELECT :root_id, '?1'",
        "SELECT :root_id, '?1' AS \"?2\"",
        "SELECT :root_id, [?1], `?2` FROM (SELECT 1 AS [?1], 2 AS `?2`)",
        "SELECT :root_id -- ?1",
        "SELECT :root_id /* ?1 */",
        "SELECT :root_id /* ?1",
    ] {
        let got = sql(&index, &query(statement)).unwrap();
        assert_eq!(got.rows[0][0], SqlValue::Integer(0), "{statement}");
    }
}

/// Past `SQLite`'s own count: a `?` numbered outside 1 to 10 is named,
/// where `SQLite` points at it; a statement whose parameters it numbers
/// past 10 is told so in its words, since the parameter it stops at may be
/// one of the two (`?10, :root_id`).
#[test]
fn p5_core_16_past_sqlite_s_count_a_number_is_named_and_the_count_said() {
    let env = TestEnv::new();
    let index = Index::open(&index(&env)).unwrap();
    for (statement, name) in [
        ("SELECT ?0", "?0"),
        ("SELECT ?11", "?11"),
        ("SELECT :root_id, :root_last, ?11", "?11"),
        ("SELECT ?99999999999999999999", "?99999999999999999999"),
    ] {
        assert_eq!(
            invalid(&index, statement),
            format!("query binds :root_id and :root_last only, and {name} is not one of them"),
            "{statement}"
        );
    }
    let names = |n: usize| {
        let names: Vec<String> = (0..n).map(|n| format!(":p{n}")).collect();
        names.join(", ")
    };
    for statement in [
        format!("SELECT {}", names(11)),
        format!("SELECT {}", ["?"; 11].join(", ")),
        format!("SELECT {}, :root_last", names(10)),
        "SELECT ?10, :root_id".to_owned(),
    ] {
        assert_eq!(
            invalid(&index, &statement),
            "too many SQL variables: query binds :root_id and :root_last only",
            "{statement}"
        );
    }
}
