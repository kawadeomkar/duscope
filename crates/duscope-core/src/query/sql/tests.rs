//! P2-QRY-07: the parts of the sandbox that run no SQL. P5-CORE-14: how it
//! tells one statement from more, and a statement that ran past its deadline
//! from one that never started. P5-SEC-11: what a failed read of the
//! functions' reader reports. P5-CORE-16: the wrapper's room, and which
//! failure names which limit. P5-SEC-23: a statement that no progress
//! handler stops ends at its deadline.

use std::fs;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use duscope_walk::MemProvider;
use rusqlite::limits::Limit;
use rusqlite::{Connection, Error, ffi};

use super::deadline::Unanswered;
use super::{
    DEFAULT_LIMIT, LIMITS, MAX_ROWS, STATEMENT_BYTES, SqlQuery, Stage, TABLES, WRAPPER_BYTES,
    failure, human_size, limit, one, rows, settled, sql, statement, timed_out, wrap,
};
use crate::envelope::SqlValue;
use crate::index::reader::tests::{Figures, page_loop, small_index};
use crate::index::{Index, SCHEMA};
use crate::query::{TreeView, scaled};
use crate::{CoreError, TimedOut};

#[test]
fn p2_qry_07_the_tables_are_the_index_layouts() {
    let created: Vec<&str> = SCHEMA
        .lines()
        .filter_map(|line| line.strip_prefix("CREATE TABLE "))
        .filter_map(|rest| rest.split_whitespace().next())
        .collect();
    let mut tables = TABLES.to_vec();
    let mut created_sorted = created.clone();
    tables.sort_unstable();
    created_sorted.sort_unstable();
    assert_eq!(tables, created_sorted);
}

#[test]
fn p2_qry_07_a_limit_counts_only_outside_parentheses_quotes_and_comments() {
    for (sql, limited) in [
        ("SELECT * FROM files", false),
        ("SELECT * FROM files LIMIT 3", true),
        ("select * from files limit 3 offset 2", true),
        ("SELECT * FROM files\nLIMIT\n3", true),
        ("SELECT * FROM (SELECT * FROM files LIMIT 3)", false),
        ("WITH t AS (SELECT 1 LIMIT 1) SELECT * FROM t", false),
        ("SELECT 'LIMIT 3' FROM files", false),
        ("SELECT \"limit\" FROM files", false),
        ("SELECT `limit`, [limit] FROM files", false),
        ("SELECT 'it''s' FROM files LIMIT 1", true),
        ("SELECT 1 -- LIMIT 3", false),
        ("SELECT 1 /* LIMIT 3 */", false),
        ("SELECT :limit, @limit, $limit", false),
        ("SELECT 1 UNION SELECT 2 LIMIT 1", true),
        ("SELECT 1 LIMIT 2; -- LIMIT", true),
        ("SELECT unlimited FROM files", false),
    ] {
        assert_eq!(statement(sql).1, limited, "{sql}");
    }
    assert_eq!(limit(false, 10_000), DEFAULT_LIMIT);
    assert_eq!(limit(false, 10), 10);
    assert_eq!(limit(true, 10_000), 10_000);
}

#[test]
fn p2_qry_07_the_statement_ends_at_its_first_semicolon() {
    assert_eq!(statement("SELECT 1; -- done").0, "SELECT 1");
    assert_eq!(statement("SELECT ';'; ").0, "SELECT ';'");
    assert_eq!(statement("SELECT 1 /* ; */").0, "SELECT 1 /* ; */");
    assert_eq!(statement("SELECT 1").0, "SELECT 1");
    // An unterminated quote runs to the end; an unterminated comment,
    // which would swallow the wrapper's parenthesis, is cut off.
    assert_eq!(statement("SELECT 'a;").0, "SELECT 'a;");
    assert_eq!(statement("SELECT 1 /* ;").0, "SELECT 1 ");
    assert!(statement("SELECT 1 LIMIT 2 /* x").1);
}

#[test]
fn p2_qry_07_human_size_is_the_tables_iec_with_one_decimal() {
    for (bytes, shown) in [
        (0, "0 B"),
        (1023, "1023 B"),
        (1024, "1.0 KiB"),
        (1536, "1.5 KiB"),
        (1_048_575, "1.0 MiB"),
        (442_708_615_168, "412.3 GiB"),
        (u64::MAX, "16.0 EiB"),
    ] {
        assert_eq!(human_size(bytes), shown, "{bytes}");
    }
    assert_eq!(scaled(999, 1000, &["B", "kB"]), "999 B");
    assert_eq!(scaled(999_950, 1000, &["B", "kB", "MB"]), "1.0 MB");
}

/// On a stack that a frame for each statement would overflow.
#[test]
fn p5_core_14_the_stack_does_not_grow_with_the_statements() {
    let many = |statement: &'static str, count| {
        let prepare = move || {
            let db = Connection::open_in_memory().unwrap();
            let first = one(&db, &statement.repeat(count));
            first.map(|found| found.is_some())
        };
        let thread = thread::Builder::new().stack_size(2 << 20).spawn(prepare);
        thread.unwrap().join().unwrap()
    };
    for (statement, count) in [("SELECT 1;", 2), ("SELECT 1;", 11_000), ("VACUUM;", 14_285)] {
        assert!(
            matches!(many(statement, count), Err(Error::MultipleStatement)),
            "{count} of {statement}"
        );
    }
    assert_eq!(many("SELECT 1;", 1), Ok(true));
    assert_eq!(many("; /* ; */ ", 5_000), Ok(false));
}

#[test]
fn p5_core_14_a_statement_that_never_started_is_not_told_it_ran() {
    let timeout = Duration::from_secs(5);
    assert_eq!(
        timed_out(Unanswered::Ran, timeout).to_string(),
        "the statement ran past the 5 s --timeout"
    );
    assert_eq!(
        timed_out(Unanswered::Behind, timeout).to_string(),
        "the statement did not run: an earlier statement, answered at its own deadline, was still \
         ending at this one's 5 s --timeout"
    );
}

/// The functions read the index through a reader of their own (`sandbox`),
/// which keeps the first read it could not make: one stopped at a budget
/// cut to the pages the file holds, fewer than it claims, fails the
/// statement `index_corrupt` with that reader's message and its
/// `budget_cut`, which chooses the hint for a sparse or planted file; the
/// verb's own index, whose budget no read spent, cannot tell. Test figures
/// cut the reader's budget to 8 pages, and a check of the whole file spends
/// it; `path` then walks from a file to its directory beside it, a block of
/// entries that the spent budget stops.
#[test]
fn p5_sec_11_a_function_read_stopped_at_a_cut_budget_reports_the_cut() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    for d in 0..200u64 {
        for f in 0..250u64 {
            tree.file(format!("d{d}/f{f}.txt"), d * 250 + f);
        }
    }
    let file = small_index(&env.tmp_dir(), &tree, "000000000001", 0);
    let pages = fs::metadata(&file).unwrap().len() / 4096;
    let index = Index::open(&file).unwrap();
    let unmapped = Figures::new(1, Some(0));
    let scan = Index::open_on(&file, Some(&unmapped)).unwrap();
    let spent = scan.quick_check();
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
    assert_eq!(scan.failure(), None);
    let q = SqlQuery {
        sql: "SELECT count(path(id)) FROM files",
        max_rows: DEFAULT_LIMIT,
        timeout: Duration::from_secs(60),
        root_id: 0,
    };
    let root_last = index.node(0).last_id;
    let deadline = Instant::now() + q.timeout;
    match rows(&file, scan, &q, root_last, deadline, false) {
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
    assert!(!index.budget_cut(), "the verb's own index read no cut");
}

/// What the wrapper adds to a statement, for the longest limit it writes,
/// fits in the room `SQLite`'s limit on a statement's length leaves beside
/// the statement's own bytes.
#[test]
fn p5_core_16_the_wrapper_fits_in_the_room_beside_the_statement() {
    let body = "SELECT 1";
    for rows in [1, DEFAULT_LIMIT, MAX_ROWS] {
        let added = wrap(body, rows).len() - body.len();
        assert!(added <= WRAPPER_BYTES, "{rows}: {added}");
    }
    let length = LIMITS
        .iter()
        .find(|(limit, _)| *limit as i32 == Limit::SQLITE_LIMIT_SQL_LENGTH as i32)
        .map(|&(_, bytes)| bytes);
    assert_eq!(
        length,
        Some(i32::try_from(STATEMENT_BYTES + WRAPPER_BYTES).unwrap())
    );
}

/// What `SQLite` says, and when, chooses the code and the words: memory
/// that runs out as the statement compiles is its program's limit or the
/// memory's, and as it runs the memory's; a value too big may be a row it
/// sorts or stores; a limit's words count where `SQLite`'s message starts
/// with them, not where a name in it holds them.
#[test]
fn p5_core_16_each_failure_names_its_limit() {
    let refused = Mutex::new(None);
    let timeout = Duration::from_secs(5);
    let program = "the statement compiles to a longer program, or takes more memory to compile, \
                   than query allows";
    let (compile, run) = (Stage::Compile, Stage::Run);
    for (code, message, stage, expected, said) in [
        (
            ffi::SQLITE_NOMEM,
            "out of memory",
            compile,
            "sql_denied",
            program,
        ),
        (
            ffi::SQLITE_NOMEM,
            "out of memory",
            run,
            "sql_denied",
            "the statement needed more than the 256 MiB of memory query allows",
        ),
        (
            ffi::SQLITE_TOOBIG,
            "statement too long",
            compile,
            "sql_denied",
            "the statement passed the 100000 bytes query allows",
        ),
        (
            ffi::SQLITE_TOOBIG,
            "string or blob too big",
            run,
            "sql_denied",
            "a value, or a row that SQLite sorts or stores, its sort key counted, passed the \
             1000000 bytes query allows",
        ),
        (
            ffi::SQLITE_ERROR,
            "LIKE or GLOB pattern too complex",
            run,
            "sql_denied",
            "a LIKE or GLOB pattern passed the 1000 bytes query allows",
        ),
        (
            ffi::SQLITE_ERROR,
            "VIEWs and/or subqueries nested too deep",
            compile,
            "sql_denied",
            "VIEWs and/or subqueries nested too deep",
        ),
        (
            ffi::SQLITE_ERROR,
            "at most 64 tables in a join",
            compile,
            "sql_denied",
            "at most 64 tables in a join",
        ),
        (
            ffi::SQLITE_ERROR,
            "variable number must be between ?1 and ?10",
            compile,
            "usage",
            "variable number must be between ?1 and ?10: query binds :root_id and :root_last \
             only",
        ),
        (
            ffi::SQLITE_ERROR,
            "too many SQL variables",
            compile,
            "usage",
            "too many SQL variables: query binds :root_id and :root_last only",
        ),
        (
            ffi::SQLITE_ERROR,
            "no such column: f.too many columns",
            compile,
            "usage",
            "no such column: f.too many columns",
        ),
        (
            ffi::SQLITE_ERROR,
            "near \"Recursion\": syntax error",
            compile,
            "usage",
            "near \"Recursion\": syntax error",
        ),
    ] {
        let e = Error::SqliteFailure(ffi::Error::new(code), Some(message.to_owned()));
        let got = failure(&e, &refused, timeout, stage);
        let code = match got {
            CoreError::SqlDenied(_) => "sql_denied",
            CoreError::SqlInvalid(_) => "usage",
            _ => "other",
        };
        assert_eq!(
            (code, got.to_string().as_str()),
            (expected, said),
            "{message}"
        );
    }
}

/// Where `SQLite` points at the parameter it refused: a `?` numbered outside
/// 1 to 10 is named, cut where its digits end; past its count, the
/// parameter it stops at is not, a `?` or a name, which may be one of the
/// two.
#[test]
fn p5_core_16_a_parameter_sqlite_points_at_is_named_if_numbered() {
    let refused = Mutex::new(None);
    let timeout = Duration::from_secs(5);
    let numbers = "variable number must be between ?1 and ?10";
    let count = "too many SQL variables";
    for (message, sql, offset, said) in [
        (numbers, "SELECT ?11", 7, "?11 is not one of them"),
        (numbers, "SELECT 1, ?0+1", 10, "?0 is not one of them"),
        (numbers, "SELECT ?123abc", 7, "?123 is not one of them"),
        (
            count,
            "SELECT ?10, :root_id",
            12,
            "too many SQL variables: query binds :root_id and :root_last only",
        ),
        (
            count,
            "SELECT ?10, ?",
            12,
            "too many SQL variables: query binds :root_id and :root_last only",
        ),
        // An offset past the text, or inside a character, cuts nothing.
        (
            numbers,
            "SELECT ?11",
            99,
            "variable number must be between ?1 and ?10: query binds :root_id and :root_last \
             only",
        ),
        (
            numbers,
            "SELECT 'é', ?11",
            9,
            "variable number must be between ?1 and ?10: query binds :root_id and :root_last \
             only",
        ),
    ] {
        let e = Error::SqlInputError {
            error: ffi::Error::new(ffi::SQLITE_ERROR),
            msg: message.to_owned(),
            sql: sql.to_owned(),
            offset,
        };
        let got = failure(&e, &refused, timeout, Stage::Compile);
        assert!(matches!(got, CoreError::SqlInvalid(_)), "{got:?}");
        let got = got.to_string();
        let said = if said.ends_with("is not one of them") {
            format!("query binds :root_id and :root_last only, and {said}")
        } else {
            said.to_owned()
        };
        assert_eq!(got, said, "{sql} at {offset}");
    }
}

/// The first `?` a statement names, with its number or without, outside
/// quotes, quoted names and comments, as `SQLite` cuts it: a `?` and the
/// digits after it.
#[test]
fn p5_core_16_the_first_question_mark_is_found_outside_quotes_and_comments() {
    for (sql, found) in [
        ("SELECT :root_id, ?1", Some("?1")),
        ("SELECT :root_id, ?", Some("?")),
        ("SELECT ?12, ?3", Some("?12")),
        ("SELECT ?1abc", Some("?1")),
        ("SELECT a?2 FROM t", Some("?2")),
        ("SELECT :root_id, ?007", Some("?007")),
        ("SELECT '?1', \"?2\", `?3`, [?4], ?5", Some("?5")),
        ("SELECT 'it''s ?1', ?2", Some("?2")),
        ("SELECT 1 -- ?1\n, ?2", Some("?2")),
        ("SELECT 1 /* ?1 */, ?2", Some("?2")),
        ("SELECT :root_id, :root_last", None),
        ("SELECT '?1' -- ?2", None),
        ("SELECT 1 /* ?1", None),
        ("SELECT 1; -- ?1", None),
    ] {
        assert_eq!(statement(sql).2, found, "{sql}");
    }
}

/// What a test waits for a statement to end, far past what it takes, so
/// that a busy machine does not fail it: it guards against one that never
/// ends.
const CEILING: Duration = Duration::from_secs(20);

/// `count(*)` of a table whose pages lead back to one another (501^7 copies
/// of its one row) is one step of `SQLite`'s, which no progress handler
/// stops. Interrupted at its deadline, it is answered `sql_timeout` and
/// ends, and the next statement on the same scan runs.
#[test]
fn p5_sec_23_a_count_over_pages_that_lead_back_ends_at_its_deadline() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&env.tmp_dir(), &tree, "000000000001", 0);
    let db = Connection::open(&file).unwrap();
    db.execute_batch("INSERT INTO shared_members VALUES (1, NULL, NULL);")
        .unwrap();
    drop(db);
    page_loop(&file, "shared_members", 6);
    let index = Index::open(&file).unwrap();
    let q = |sql| SqlQuery {
        sql,
        max_rows: DEFAULT_LIMIT,
        timeout: Duration::from_secs(1),
        root_id: 0,
    };
    let started = Instant::now();
    let answer = sql(&index, &q("SELECT count(*) FROM shared_members"));
    let answered = started.elapsed();
    assert!(
        matches!(answer, Err(CoreError::SqlTimeout(TimedOut::Ran(1)))),
        "{answer:?}"
    );
    assert!(settled(Instant::now() + CEILING), "the statement runs on");
    let ended = started.elapsed();
    let next = sql(&index, &q("SELECT count(1) FROM files")).unwrap();
    assert_eq!(next.rows, [[SqlValue::Integer(1)]]);
    eprintln!("answered after {answered:?}, ended by {ended:?}");
}

/// A statement whose file took its whole deadline to open is answered
/// `sql_timeout` before it starts: past the deadline, `SELECT 1` would end
/// before the progress handler is first called, and answer.
#[test]
fn p5_sec_23_a_statement_whose_file_took_its_deadline_to_open_does_not_start() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let file = small_index(&env.tmp_dir(), &tree, "000000000001", 0);
    let scan = Index::open(&file).unwrap();
    let root_last = scan.node(0).last_id;
    let q = SqlQuery {
        sql: "SELECT 1",
        max_rows: DEFAULT_LIMIT,
        timeout: Duration::from_secs(1),
        root_id: 0,
    };
    let answer = rows(&file, scan, &q, root_last, Instant::now(), false);
    assert!(
        matches!(answer, Err(CoreError::SqlTimeout(TimedOut::Ran(1)))),
        "{answer:?}"
    );
}
