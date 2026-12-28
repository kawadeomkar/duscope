//! P5-SEC-23: a statement over a saved scan ends at its deadline, whatever
//! it is doing. `count(*)` of a table whose pages lead back to one another
//! is one step of `SQLite`'s, which no progress handler stops: through
//! `query --sql` it is answered `sql_timeout` and the process ends, and
//! through `duscope mcp` the calls after it run.
//!
//! Each run is held to a ceiling far past what it takes, so that a busy
//! machine does not fail it: what the tests guard against is a statement,
//! or a server waiting for one, that never ends.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use rusqlite::Connection;
use serde_json::{Value, json};

/// The most a run here may take.
const CEILING: Duration = Duration::from_secs(120);

/// The statement no progress handler stops.
const COUNT: &str = "SELECT count(*) FROM shared_members";

/// A small tree, canonical, scanned and saved: it and its saved scan's file,
/// whose `shared_members` b-tree is then made a graph of pages that lead
/// back to one another ([`lead_back`]).
fn crafted(env: &TestEnv) -> (PathBuf, PathBuf) {
    let root = env.work_dir().join("tree");
    for name in ["a", "b", "sub/c"] {
        let file = root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, b"x").unwrap();
    }
    let root = root.canonicalize().unwrap();
    let out = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = envelope["scan"]["id"].as_str().unwrap();
    let file = env.index_dir().join(format!("scans/{id}.db"));
    let db = Connection::open(&file).unwrap();
    db.execute_batch("INSERT INTO shared_members VALUES (1, NULL, NULL);")
        .unwrap();
    drop(db);
    lead_back(&file, "shared_members", 6);
    (root, file)
}

/// `n` as `SQLite` writes a varint, for keys below 2^56.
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
/// rowid that fits in one leaf page, a graph of pages that lead back to one
/// another: its root an interior page whose 500 cells and right child all
/// point at the next of `depth` such pages, the last of which points at a
/// copy of the leaf. Each page is well formed on its own, so the file opens
/// as the saved scan it was; a count of the table meets the leaf
/// 501^(`depth` + 1) times.
fn lead_back(file: &Path, table: &str, depth: usize) {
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

/// What `command` wrote and how it ended, and how long it took; it is
/// killed, failing the test, once it has run for [`CEILING`].
fn bounded(env: &TestEnv, name: &str, command: &mut Command) -> (ExitStatus, Value, Duration) {
    let stdout = env.tmp_dir().join(format!("{name}.out"));
    let stderr = env.tmp_dir().join(format!("{name}.err"));
    let started = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).unwrap())
        .stderr(File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > CEILING {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("{name} still ran after {CEILING:?}");
        }
        thread::sleep(Duration::from_millis(10));
    };
    let took = started.elapsed();
    let out = fs::read(&stdout).unwrap();
    let envelope = serde_json::from_slice(&out).unwrap_or_else(|e| {
        panic!(
            "{name}: {e}: {}\n{}",
            String::from_utf8_lossy(&out),
            fs::read_to_string(&stderr).unwrap()
        )
    });
    (status, envelope, took)
}

/// `query --sql STATEMENT --timeout 1` on the tree: its exit, envelope and
/// time.
fn query(env: &TestEnv, root: &Path, name: &str, sql: &str) -> (ExitStatus, Value, Duration) {
    let mut command = env.cmd();
    command
        .arg("query")
        .arg(root)
        .args(["--sql", sql, "--timeout", "1", "--json"]);
    bounded(env, name, &mut command)
}

/// The file opens and answers as a saved scan; a count the progress handler
/// stops, and the count it does not, are each answered `sql_timeout`, and
/// the process ends. It passes before the interrupt too, as the command line
/// ends its process after its answer: it guards that half, and that the file
/// is one the binary reads, while the tests of the sandbox and of `duscope
/// mcp` hold the statement's end.
#[test]
fn p5_sec_23_query_answers_a_count_over_pages_that_lead_back_at_its_deadline() {
    let env = TestEnv::new();
    let (root, _) = crafted(&env);
    let (status, envelope, _) = query(&env, &root, "files", "SELECT count(*) FROM files");
    assert!(status.success(), "{envelope}");
    assert_eq!(envelope["result"]["rows"], json!([[3]]));
    for (name, sql) in [
        ("count-1", "SELECT count(1) FROM shared_members"),
        ("count-star", COUNT),
    ] {
        let (status, envelope, took) = query(&env, &root, name, sql);
        assert_eq!(status.code(), Some(1), "{sql}: {envelope}");
        assert_eq!(
            envelope["error"]["code"], "sql_timeout",
            "{sql}: {envelope}"
        );
        eprintln!("{sql}: answered and ended in {took:?}");
    }
}

/// `duscope mcp --roots ROOT`, sent `requests` and then the end of its
/// input: each response, with when it came, and how the server ended.
fn serve(env: &TestEnv, root: &Path, requests: &[Value]) -> (Vec<(Duration, Value)>, ExitStatus) {
    let started = Instant::now();
    let mut child = env
        .cmd()
        .arg("mcp")
        .arg("--roots")
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sent, lines) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            sent.send((
                started.elapsed(),
                serde_json::from_str::<Value>(&line).unwrap(),
            ))
            .unwrap();
        }
    });
    let mut stdin = child.stdin.take().unwrap();
    for request in requests {
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > CEILING {
            child.kill().unwrap();
            child.wait().unwrap();
            let lines: Vec<_> = lines.try_iter().collect();
            panic!("the server still ran after {CEILING:?}: {lines:?}");
        }
        thread::sleep(Duration::from_millis(10));
    };
    reader.join().unwrap();
    (lines.try_iter().collect(), status)
}

/// A 2026-07-28 tool call.
fn call(id: u64, tool: &str, arguments: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            },
            "name": tool,
            "arguments": arguments,
        },
    })
}

/// The call is answered `sql_timeout` at its 5 s deadline and its statement
/// ends: the calls behind it, a statement and then the list of scans, wait
/// for it and run, each within its own 30 s.
#[test]
fn p5_sec_23_a_count_over_pages_that_lead_back_holds_up_no_later_call() {
    let env = TestEnv::new();
    let (root, _) = crafted(&env);
    let (responses, status) = serve(
        &env,
        &root,
        &[
            call(1, "duscope_query", &json!({"sql": COUNT})),
            call(
                2,
                "duscope_query",
                &json!({"sql": "SELECT count(*) AS n FROM files"}),
            ),
            call(3, "duscope_scans", &json!({})),
        ],
    );
    assert!(status.success(), "{status:?}");
    let result = |id: u64| {
        let (at, response) = responses
            .iter()
            .find(|(_, response)| response["id"] == id)
            .unwrap_or_else(|| panic!("no response to {id}: {responses:?}"));
        eprintln!("response {id} after {at:?}");
        response["result"]["structuredContent"].clone()
    };
    let first = result(1);
    assert_eq!(first["error"]["code"], "sql_timeout", "{first}");
    let second = result(2);
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["result"]["rows"], json!([[3]]), "{second}");
    let third = result(3);
    assert_eq!(third["ok"], true, "{third}");
    assert_eq!(third["entries"].as_array().unwrap().len(), 1, "{third}");
}
