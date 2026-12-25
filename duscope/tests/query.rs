//! P2-QRY-07: `query --sql` through the binary: a golden of `--plain`, the
//! envelope, the refusals' codes and exit codes, `--timeout 1` stopping a
//! cross join, a path binding `:root_id`, and a scan run for the verb.
//!
//! P5-CORE-14: `--timeout` against what `SQLite` does without looking at the
//! clock, in this build and, in `just platform-tests`, in a release build.
//!
//! P5-MCP-02: the answer held to 16 MiB as JSON writes it, for the values
//! JSON writes longest (control characters, BLOBs, quotes) and for its
//! column names, and what that leaves on disk; a spilled answer's preview
//! within `--max-chars`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use duscope_testkit::{TestEnv, golden};
use serde_json::Value;

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The error code and exit code of a failed run.
fn refused(out: &Output) -> (String, i32) {
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    (
        error["error"]["code"].as_str().unwrap().to_owned(),
        out.status.code().unwrap(),
    )
}

/// A tree of files of known lengths, canonical.
fn tree(env: &TestEnv, name: &str) -> PathBuf {
    let root = env.tmp_dir().join(name);
    for (path, size) in [
        ("a.bin", 3000),
        ("b.txt", 100),
        ("sub/c.log", 2000),
        ("sub/deeper/d", 0),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, vec![b'x'; size]).unwrap();
    }
    fs::canonicalize(root).unwrap()
}

fn save(env: &TestEnv, root: &Path) {
    ok(&run(
        env,
        &[
            "scan",
            root.to_str().unwrap(),
            "--save",
            "--json",
            "--threads",
            "4",
        ],
    ));
}

const LARGEST: &str =
    "SELECT CAST(name AS TEXT) AS name, apparent, kind FROM files ORDER BY apparent DESC, name";

#[test]
fn p2_qry_07_golden_of_plain_on_a_tree() {
    let env = TestEnv::new();
    let root = tree(&env, "tree");
    save(&env, &root);
    let out = run(
        &env,
        &[
            "query",
            root.to_str().unwrap(),
            "--sql",
            LARGEST,
            "--plain",
            "--header",
        ],
    );
    assert!(out.status.success());
    // A heading line, then a record per row.
    golden(
        "query_plain_largest.snap",
        &String::from_utf8(out.stdout).unwrap(),
    );
    // The envelope, and a refusal's.
    let out = run(
        &env,
        &["query", root.to_str().unwrap(), "--sql", LARGEST, "--json"],
    );
    assert!(out.status.success());
    let os = std::env::consts::OS;
    golden(
        &format!("query_json_largest@{os}.snap"),
        &duscope_testkit::normalize(&String::from_utf8(out.stdout).unwrap(), &root),
    );
    let out = run(
        &env,
        &[
            "query",
            root.to_str().unwrap(),
            "--sql",
            "DELETE FROM files",
            "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    golden(
        "error_json_sql_denied.snap",
        &duscope_testkit::normalize(&String::from_utf8(out.stdout).unwrap(), &root),
    );
}

#[test]
fn p2_qry_07_the_envelope_carries_the_query_and_the_answer() {
    let env = TestEnv::new();
    let root = tree(&env, "tree");
    save(&env, &root);
    let path = root.to_str().unwrap();
    let sql = "SELECT name, apparent FROM files ORDER BY apparent DESC LIMIT 2";
    let answer = ok(&run(&env, &["query", path, "--sql", sql, "--json"]));
    assert_eq!(answer["ok"], true);
    let query = &answer["query"];
    assert_eq!(query["command"], "query");
    assert_eq!(query["path"], path);
    assert_eq!(query["sql"], sql);
    assert_eq!(query["limit"], 10_000);
    assert_eq!(query["max_rows"], 10_000);
    assert_eq!(query["timeout_ms"], 5_000);
    let result = &answer["result"];
    assert_eq!(result["columns"], serde_json::json!(["name", "apparent"]));
    // Names are BLOBs: base64 of "a.bin".
    assert_eq!(
        result["rows"],
        serde_json::json!([[{"$bytes": "YS5iaW4="}, 3000], [{"$bytes": "Yy5sb2c="}, 2000]])
    );
    assert_eq!(result["row_count"], 2);
    assert_eq!(result["truncated"], false);
    assert!(answer["scan"]["id"].is_string());
    // Without a LIMIT, 25 at most; --max-rows lowers it.
    let answer = ok(&run(
        &env,
        &[
            "query",
            path,
            "--sql",
            "SELECT id FROM files",
            "--max-rows",
            "2",
            "--json",
        ],
    ));
    assert_eq!(answer["query"]["limit"], 2);
    assert_eq!(answer["result"]["row_count"], 2);
    assert_eq!(answer["result"]["truncated"], true);
}

#[test]
fn p2_qry_07_refusals_have_their_codes_and_exit_codes() {
    let env = TestEnv::new();
    let root = tree(&env, "tree");
    save(&env, &root);
    let path = root.to_str().unwrap();
    for (sql, code, exit) in [
        ("PRAGMA table_info(files)", "sql_denied", 1),
        ("ATTACH 'other.db' AS other", "sql_denied", 1),
        ("SELECT load_extension('x')", "sql_denied", 1),
        ("DELETE FROM files", "sql_denied", 1),
        ("SELECT * FROM sqlite_master", "sql_denied", 1),
        ("SELECT 1; SELECT 2", "sql_denied", 1),
        ("SELEC 1", "usage", 2),
        ("SELECT * FROM nowhere", "usage", 2),
    ] {
        let out = run(&env, &["query", path, "--sql", sql, "--json"]);
        assert_eq!(refused(&out), (code.to_owned(), exit), "{sql}");
    }
    for flags in [
        ["--max-rows", "10001"],
        ["--max-rows", "0"],
        ["--timeout", "61"],
        ["--timeout", "0"],
    ] {
        let mut args = vec!["query", path, "--sql", "SELECT 1", "--json"];
        args.extend(flags);
        assert_eq!(
            refused(&run(&env, &args)),
            ("usage".to_owned(), 2),
            "{flags:?}"
        );
    }
}

#[test]
fn p2_qry_07_timeout_1_interrupts_a_cross_join() {
    let env = TestEnv::new();
    let home = fs::canonicalize(env.fixtures().path("home")).unwrap();
    save(&env, &home);
    let started = Instant::now();
    let out = run(
        &env,
        &[
            "query",
            home.to_str().unwrap(),
            "--sql",
            "SELECT count(*) FROM files a, files b, files c, files d, files e",
            "--timeout",
            "1",
            "--json",
        ],
    );
    let elapsed = started.elapsed();
    assert_eq!(refused(&out), ("sql_timeout".to_owned(), 1));
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["retryable"], true);
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
}

/// Statements that take a second to hours and never come to where `SQLite`
/// looks at the clock, under `--timeout 1`.
fn timeout_1_holds_for_a_row_that_takes_long() {
    let env = TestEnv::new();
    let root = tree(&env, "tree");
    save(&env, &root);
    let half = "printf('%.*c', 999999, 'a'), printf('%.*c', 500000, 'a') || 'b'";
    // `printf` alone makes the longest value on macOS only.
    let set = "printf('%.*c', 999999, 'a') || 'a', printf('%.*c', 83332, 'b') || 'a'";
    let ltrim = format!("ltrim({set})");
    // No function: numbers read from long text.
    let sum = vec!["a"; 90].join(" + ");
    for sql in [
        format!("SELECT {ltrim}"),
        format!("SELECT rtrim({set})"),
        format!("SELECT trim({set})"),
        format!("SELECT instr({half})"),
        format!("SELECT replace({half}, '')"),
        format!("SELECT {}", vec![ltrim; 100].join(", ")),
        format!(
            "WITH t AS MATERIALIZED (SELECT printf('%.*c', 999000, '7') AS a) SELECT {} FROM t",
            vec![sum; 100].join(", ")
        ),
    ] {
        let started = Instant::now();
        let out = run(
            &env,
            &[
                "query",
                root.to_str().unwrap(),
                "--sql",
                &sql,
                "--timeout",
                "1",
                "--json",
            ],
        );
        let elapsed = started.elapsed();
        let sql = &sql[..60];
        assert_eq!(refused(&out), ("sql_timeout".to_owned(), 1), "{sql}");
        // A quarter of a second past the deadline, and what a busy machine
        // takes to start the process.
        assert!(elapsed < Duration::from_secs(4), "{sql}: {elapsed:?}");
    }
}

#[test]
fn p5_core_14_timeout_1_holds_for_a_row_that_takes_long() {
    timeout_1_holds_for_a_row_that_takes_long();
}

#[test]
#[ignore = "for the release build; just platform-tests, DUSCOPE_TEST_PLATFORM=1"]
fn p5_core_14_timeout_1_holds_for_a_row_that_takes_long_in_a_release_build() {
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    timeout_1_holds_for_a_row_that_takes_long();
}

#[test]
fn p2_qry_07_a_path_inside_a_saved_scan_binds_root_id() {
    let env = TestEnv::new();
    let root = tree(&env, "tree");
    save(&env, &root);
    let sub = root.join("sub");
    let answer = ok(&run(
        &env,
        &[
            "query",
            sub.to_str().unwrap(),
            "--sql",
            "SELECT path(:root_id), count(*) FROM files WHERE under(id, :root_id)",
            "--json",
        ],
    ));
    assert_eq!(answer["query"]["path"], sub.to_str().unwrap());
    assert_eq!(
        answer["result"]["rows"],
        serde_json::json!([[sub.to_str().unwrap(), 2]])
    );
}

#[test]
fn p2_qry_07_without_a_saved_scan_it_scans_first() {
    let env = TestEnv::new();
    let kept = tree(&env, "kept");
    let count = "SELECT count(*) FROM files";
    let answer = ok(&run(
        &env,
        &["query", kept.to_str().unwrap(), "--sql", count, "--json"],
    ));
    assert_eq!(answer["result"]["rows"], serde_json::json!([[4]]));
    // Saved, and read the next time.
    let scans = ok(&run(&env, &["scans", "--json"]));
    assert_eq!(scans["entries"].as_array().unwrap().len(), 1);
    let again = ok(&run(
        &env,
        &[
            "query",
            kept.to_str().unwrap(),
            "--sql",
            count,
            "--no-scan",
            "--json",
        ],
    ));
    assert_eq!(again["scan"]["id"], answer["scan"]["id"]);
    // --no-save: the index is written aside and removed.
    let passing = tree(&env, "passing");
    let answer = ok(&run(
        &env,
        &[
            "query",
            passing.to_str().unwrap(),
            "--sql",
            count,
            "--no-save",
            "--json",
        ],
    ));
    assert_eq!(answer["result"]["rows"], serde_json::json!([[4]]));
    let scans = ok(&run(&env, &["scans", "--json"]));
    assert_eq!(scans["entries"].as_array().unwrap().len(), 1);
    let left: Vec<_> = fs::read_dir(env.tmp_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("duscope-query-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn p2_qry_07_people_get_a_table_and_a_footer() {
    let env = TestEnv::new();
    let root = tree(&env, "tree");
    save(&env, &root);
    let out = run(
        &env,
        &[
            "query",
            root.to_str().unwrap(),
            "--sql",
            LARGEST,
            "--format",
            "table",
        ],
    );
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines
            .first()
            .map(|l| l.split_whitespace().collect::<Vec<_>>()),
        Some(vec!["name", "apparent", "kind"])
    );
    assert!(
        lines[1].contains("a.bin") && lines[1].contains("3000"),
        "{text}"
    );
    assert!(
        lines.last().unwrap().starts_with("4 rows · saved scan "),
        "{text}"
    );
    // The footer names what gets more rows.
    let out = run(
        &env,
        &[
            "query",
            root.to_str().unwrap(),
            "--sql",
            "SELECT id FROM files",
            "--max-rows",
            "2",
            "--format",
            "table",
        ],
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.lines()
            .last()
            .unwrap()
            .starts_with("2 rows, the limit of 2: raise --max-rows for more · "),
        "{text}"
    );
    // A floating-point value reads as the JSON writes it.
    let out = run(
        &env,
        &[
            "query",
            root.to_str().unwrap(),
            "--sql",
            "SELECT 3.0 AS x, 1e300 AS y, 9e999 AS z",
            "--plain",
            "--header",
        ],
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "x\ty\tz\n3.0\t1e+300\t\n"
    );
}

/// The bytes an answer's column names and rows may take as JSON
/// (`sql::ANSWER_BYTES`).
const ANSWER_BYTES: u64 = 16 << 20;

/// `rows` rows of one `value`, an SQL expression.
fn repeated(value: &str, rows: u32) -> String {
    format!(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {rows}) \
         SELECT {value} AS v FROM c"
    )
}

/// The values JSON writes longest, each 999,999 bytes, and how many rows of
/// one fit in 16 MiB as JSON writes them: a control character in six bytes
/// (`\u0001`), a BLOB in four for three (base64), a quote in two (`\"`).
const LONGEST: [(&str, &str, u32); 3] = [
    ("control", "printf('%.*c', 999999, CAST(x'01' AS TEXT))", 2),
    ("blob", "CAST(printf('%.*c', 999999, 'a') AS BLOB)", 12),
    ("quote", "printf('%.*c', 999999, '\"')", 8),
];

/// P5-MCP-02: an answer of the values JSON writes longest is answered up to
/// 16 MiB as JSON writes it, and refused (`sql_denied`) one row past: three
/// rows of control characters, 3 MB of values, are refused. What the
/// answer leaves on disk is the spill, whose bytes stay under the bound,
/// and its stub on stdout within `--max-chars`; under `--plain` the values
/// as they are.
#[test]
fn p5_mcp_02_an_answer_is_held_to_16_mib_as_json_writes_it() {
    let env = TestEnv::new();
    let root = tree(&env, "t");
    save(&env, &root);
    let path = root.to_str().unwrap();
    for (kind, value, fit) in LONGEST {
        let past = run(
            &env,
            &["query", path, "--sql", &repeated(value, fit + 1), "--json"],
        );
        assert_eq!(refused(&past), ("sql_denied".to_owned(), 1), "{kind}");
        let error: Value = serde_json::from_slice(&past.stdout).unwrap();
        let message = error["error"]["message"].as_str().unwrap();
        assert!(message.contains("16 MiB"), "{kind}: {message}");
        let stub = ok(&run(
            &env,
            &["query", path, "--sql", &repeated(value, fit), "--json"],
        ));
        assert_eq!(stub["spilled"]["rows"], fit, "{kind}");
        let file = Path::new(stub["spilled"]["path"].as_str().unwrap());
        let bytes = fs::metadata(file).unwrap().len();
        assert_eq!(bytes, stub["spilled"]["bytes"].as_u64().unwrap(), "{kind}");
        assert!(bytes > ANSWER_BYTES / 2, "{kind}: {bytes}");
        // The rows, and the envelope's few other fields.
        assert!(bytes < ANSWER_BYTES + (64 << 10), "{kind}: {bytes}");
        let whole: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(whole["result"]["row_count"], fit, "{kind}");
        let preview = serde_json::to_string(&stub["preview"]).unwrap();
        assert!(preview.chars().count() <= 24_000, "{kind}");
        fs::remove_file(file).unwrap();
        // --plain writes the values as they are: never more than JSON.
        let plain = run(
            &env,
            &["query", path, "--sql", &repeated(value, fit), "--plain"],
        );
        assert!(plain.status.success(), "{kind}");
        let written = plain.stdout.len() as u64;
        assert!(written >= u64::from(fit) * 999_999, "{kind}: {written}");
        assert!(written < ANSWER_BYTES, "{kind}: {written}");
    }
}

/// `SELECT *, *, …` of a one-row table of one column, named `name` and
/// holding `value`, an SQL expression: 100 columns of that name, the most
/// a statement may have.
fn named(name: &str, value: &str) -> String {
    format!(
        "WITH c AS (SELECT {value} AS \"{name}\") SELECT {} FROM c",
        vec!["*"; 100].join(", ")
    )
}

/// The spill files in the index directory's `out`.
fn spills(env: &TestEnv) -> usize {
    fs::read_dir(env.index_dir().join("out")).map_or(0, Iterator::count)
}

/// P5-MCP-02: the answer's column names, and the statement the envelope
/// repeats, count with its rows, as JSON writes them. 100 names of 99,000
/// control characters, 59.4 MB as JSON, are refused before a row is read,
/// and leave nothing on disk; the same names in a letter, 9.9 MB, are
/// answered. Names of 10,000 control characters (6 MB) with one row of 100
/// values of 108,000 letters (10.8 MB, which alone fit) are refused; of
/// 107,000 letters, answered, the spill holding the names, the row and the
/// envelope's few other fields. 17 rows of 970,000 letters are answered,
/// and refused behind a comment of 99,000 control characters (594 KB as
/// JSON).
#[test]
fn p5_mcp_02_an_answer_counts_its_column_names_and_statement_as_json_writes_them() {
    let env = TestEnv::new();
    let root = tree(&env, "t");
    save(&env, &root);
    let path = root.to_str().unwrap();
    let denied = |sql: &str| {
        let past = run(&env, &["query", path, "--sql", sql, "--json"]);
        assert_eq!(refused(&past), ("sql_denied".to_owned(), 1));
        let error: Value = serde_json::from_slice(&past.stdout).unwrap();
        let message = error["error"]["message"].as_str().unwrap().to_owned();
        assert!(
            message.contains("column names") && message.contains("16 MiB"),
            "{message}"
        );
        assert_eq!(spills(&env), 0);
    };
    // A spilled answer's file: its envelope, and its length.
    let spilled = |sql: &str| {
        let stub = ok(&run(&env, &["query", path, "--sql", sql, "--json"]));
        let file = PathBuf::from(stub["spilled"]["path"].as_str().unwrap());
        let bytes = fs::metadata(&file).unwrap().len();
        let whole: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        fs::remove_file(&file).unwrap();
        (whole, bytes)
    };
    denied(&named(&"\u{1}".repeat(99_000), "1"));
    let letters = "x".repeat(99_000);
    let (whole, _) = spilled(&named(&letters, "1"));
    assert_eq!(whole["result"]["columns"].as_array().unwrap().len(), 100);
    assert_eq!(whole["result"]["columns"][99], letters.as_str());
    // The names and the row together.
    let control = "\u{1}".repeat(10_000);
    let row = |n: u32| format!("printf('%.*c', {n}, 'x')");
    denied(&named(&control, &row(108_000)));
    let (whole, bytes) = spilled(&named(&control, &row(107_000)));
    assert_eq!(whole["result"]["row_count"], 1);
    assert!(bytes > 16_000_000, "{bytes}");
    assert!(bytes < ANSWER_BYTES + (64 << 10), "{bytes}");
    // The statement and the rows together.
    let rows = repeated("printf('%.*c', 970000, 'x')", 17);
    let (whole, bytes) = spilled(&rows);
    assert_eq!(whole["result"]["row_count"], 17);
    assert!(bytes < ANSWER_BYTES + (64 << 10), "{bytes}");
    denied(&format!("/*{}*/\n{rows}", "\u{1}".repeat(99_000)));
}

/// P5-MCP-02: five values of 1 MB spill, and the stub's preview fits
/// `--max-chars`: the first row, its value cut short to a start of itself,
/// and `preview_truncated` saying so. Rows that fit whole keep the five.
#[test]
fn p5_mcp_02_a_preview_of_five_1_mb_values_fits_max_chars() {
    let env = TestEnv::new();
    let root = tree(&env, "t");
    save(&env, &root);
    let path = root.to_str().unwrap();
    let five = repeated("printf('%.*c', 999999, 'x')", 5);
    for (max, args) in [(24_000, vec![]), (2_000, vec!["--max-chars", "2000"])] {
        let mut line = vec!["query", path, "--sql", &five, "--json"];
        line.extend(args);
        let stub = ok(&run(&env, &line));
        assert_eq!(stub["spilled"]["rows"], 5);
        assert_eq!(stub["preview_truncated"], true);
        let preview = stub["preview"].as_array().unwrap();
        assert_eq!(preview.len(), 1, "{max}");
        let value = preview[0][0].as_str().unwrap();
        assert!(
            !value.is_empty() && value.bytes().all(|b| b == b'x'),
            "{max}"
        );
        let chars = serde_json::to_string(&stub["preview"])
            .unwrap()
            .chars()
            .count();
        assert!(chars <= max, "{chars} > {max}");
        // Close to it: the row is cut by as much as it must be.
        assert!(chars > max - 10, "{chars} < {max}");
        fs::remove_file(stub["spilled"]["path"].as_str().unwrap()).unwrap();
    }
    // Five short rows past --max-chars: the five, whole.
    let short = repeated("printf('%.*c', 100, 'x')", 30);
    let stub = ok(&run(
        &env,
        &[
            "query",
            path,
            "--sql",
            &short,
            "--json",
            "--max-chars",
            "1000",
        ],
    ));
    assert_eq!(stub["preview"].as_array().unwrap().len(), 5);
    assert_eq!(stub["preview_truncated"], false);
    assert_eq!(stub["preview"][4][0], "x".repeat(100));
}
