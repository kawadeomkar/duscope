//! A read of a saved scan's table by ranges of ids moves forward, however
//! the file's pages lie: each page's rows are held to the ids it asked for,
//! in order, so a file whose `files` table leads from its last rows back to
//! its first fails `index_corrupt`, exit 5, where `caches` read the same
//! page again for ever, and over MCP held every later call of the session.
//!
//! The file is made by the test: a scan it saves of 3,000 empty files, the
//! files renamed `CACHEDIR.TAG` (the tag `caches` reads, so that every row
//! is one it reads), and a copy whose `files` b-tree root page points its
//! last child pointers at the table's first leaves. Each check ends within
//! [`CEILING`], so that a read that never ends fails the test rather than
//! hold the suite.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs::{self, DirBuilder, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use rusqlite::Connection;
use serde_json::{Value, json};

/// How long a verb, or an MCP session of three calls, may take on the
/// 3,000-file scan before the test calls it a hang: an honest answer takes
/// well under a second in a debug build, and the MCP server's deadline for
/// a call (30 s) is past it.
const CEILING: Duration = Duration::from_secs(20);

/// Files in the saved tree.
const FILES: usize = 3000;

/// The saved scan in two index directories of the test's, each holding it
/// alone: as saved, its files renamed, and that copy made to lead back.
struct Saved {
    /// The scanned root, canonical.
    root: PathBuf,
    /// The scan's id.
    id: String,
    honest: PathBuf,
    crafted: PathBuf,
}

/// Saves a scan of a root of [`FILES`] empty files and one subdirectory
/// after them (the highest id is a directory's, so that the open's check of
/// the highest id holds however the files' rows read), renames every file
/// `CACHEDIR.TAG` in a copy, and makes a second copy of that whose `files`
/// table leads back ([`lead_back`]).
fn saved(env: &TestEnv) -> Saved {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("t");
    fs::create_dir_all(root.join("zz")).unwrap();
    for n in 1..=FILES {
        File::create(root.join(format!("f{n:04}"))).unwrap();
    }
    let out = env
        .cmd()
        .args(["scan", root.to_str().unwrap(), "--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let scan: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = scan["scan"]["id"].as_str().unwrap().to_owned();
    let name = format!("{id}.db");
    let copy = |case: &str| {
        let dir = env.tmp_dir().join(case);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.join("scans"))
            .unwrap();
        (dir.clone(), dir.join("scans").join(&name))
    };
    let (honest, file) = copy("honest");
    fs::copy(env.index_dir().join("scans").join(&name), &file).unwrap();
    let db = Connection::open(&file).unwrap();
    db.execute_batch("UPDATE files SET name = CAST('CACHEDIR.TAG' AS BLOB); VACUUM;")
        .unwrap();
    drop(db);
    let (crafted, copied) = copy("crafted");
    fs::copy(&file, &copied).unwrap();
    lead_back(&copied, "files");
    Saved {
        root,
        id,
        honest,
        crafted,
    }
}

/// Points the child pointers at the end of the root page of `table`'s
/// b-tree (in the index at `file`), the last 35% of them and its right-most
/// one, at the children its first cells point at, which are its first
/// leaves: each page stays well formed, and the divider keys are kept, so a
/// read in id order meets the table's rows up to the last child kept, then
/// those of its first leaves again. A read that seeks an id past there
/// meets low ids, which `SQLite` does not check against the lower bound it
/// sought. A table whose root is a leaf, or whose root's children are not
/// leaves, fails the test: the tree [`saved`] saves has two levels.
fn lead_back(file: &Path, table: &str) {
    let db = Connection::open(file).unwrap();
    let root: i64 = db
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = ?1",
            [table],
            |row| row.get(0),
        )
        .unwrap();
    drop(db);
    let root = usize::try_from(root).unwrap();
    let mut data = fs::read(file).unwrap();
    let page_size = match u16::from_be_bytes([data[16], data[17]]) {
        1 => 65_536,
        size => usize::from(size),
    };
    let at = (root - 1) * page_size;
    let u16_at =
        |data: &[u8], off: usize| usize::from(u16::from_be_bytes([data[off], data[off + 1]]));
    assert_eq!(
        data[at], 0x05,
        "{table}'s root is not an interior table page"
    );
    let cells = u16_at(&data, at + 3);
    let pointers: Vec<usize> = (0..cells)
        .map(|i| at + u16_at(&data, at + 12 + 2 * i))
        .collect();
    let child = |data: &[u8], cell: usize| data[cell..cell + 4].to_vec();
    let leaf = |data: &[u8], page: &[u8]| {
        let page = usize::try_from(u32::from_be_bytes(page.try_into().unwrap())).unwrap();
        data[(page - 1) * page_size]
    };
    let led = cells * 35 / 100;
    assert!(led >= 4 && cells - led > led, "{cells} cells");
    let firsts: Vec<Vec<u8>> = pointers[..=led]
        .iter()
        .map(|&cell| child(&data, cell))
        .collect();
    for page in &firsts {
        assert_eq!(
            leaf(&data, page),
            0x0d,
            "a child of {table}'s root is not a leaf"
        );
    }
    for (i, &cell) in pointers[cells - led..].iter().enumerate() {
        data[cell..cell + 4].copy_from_slice(&firsts[i]);
    }
    data[at + 8..at + 12].copy_from_slice(&firsts[led]);
    fs::write(file, data).unwrap();
}

/// duscope's exit code, envelope and time for `args --json` with
/// `--index-dir dir`, failing the test if it has not answered within
/// [`CEILING`] (and ending it then).
fn answer(env: &TestEnv, dir: &Path, args: &[&str]) -> (Option<i32>, Value, Duration) {
    let mut json = args.to_vec();
    json.push("--json");
    let (code, out, err, took) = run(env, dir, &json);
    let envelope = serde_json::from_slice(&out).unwrap_or_else(|e| {
        panic!(
            "{args:?}: {e}: {}{}",
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&err)
        )
    });
    (code, envelope, took)
}

/// duscope's exit code, stdout, stderr and time for `args` with
/// `--index-dir dir`, failing the test if it has not answered within
/// [`CEILING`] (and ending it then).
fn run(env: &TestEnv, dir: &Path, args: &[&str]) -> (Option<i32>, Vec<u8>, Vec<u8>, Duration) {
    let out = dir.with_extension(format!("{}.out", args[0]));
    let err = dir.with_extension(format!("{}.err", args[0]));
    let mut child = env
        .cmd()
        .args(args)
        .arg("--index-dir")
        .arg(dir)
        .stdout(File::create(&out).unwrap())
        .stderr(File::create(&err).unwrap())
        .spawn()
        .unwrap();
    let began = Instant::now();
    let status = ended(&mut child, began);
    let took = began.elapsed();
    let Some(status) = status else {
        panic!("{args:?} did not answer within {CEILING:?}");
    };
    (
        status.code(),
        fs::read(&out).unwrap(),
        fs::read(&err).unwrap(),
        took,
    )
}

/// The child's exit status once it ends, if that is within [`CEILING`] of
/// `began`; past it the child is killed and `None` returned.
fn ended(child: &mut std::process::Child, began: Instant) -> Option<ExitStatus> {
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if began.elapsed() > CEILING {
            child.kill().unwrap();
            child.wait().unwrap();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `caches` on the scan whose `files` table leads back fails
/// `index_corrupt`, exit 5, at once, where it read on for ever; on the
/// honest copy it answers as before. Every other verb that reads the scan
/// still answers, or fails `index_corrupt`, within the ceiling.
#[test]
fn p5_sec_24_caches_on_a_scan_whose_rows_lead_back_fails_index_corrupt() {
    let env = TestEnv::new();
    let saved = saved(&env);
    let caches = ["caches", "--min-size", "0", "--scan", &saved.id];
    // An answer that finds no cache: no `CACHEDIR.TAG` is on the disk,
    // where `caches` reads a tag's signature.
    let (code, envelope, took) = answer(&env, &saved.honest, &caches);
    eprintln!("caches, honest: {took:?}");
    assert_eq!(code, Some(0), "{envelope}");
    assert_eq!(envelope["ok"], true, "{envelope}");
    assert_eq!(envelope["total_count"], 0, "{envelope}");
    assert_eq!(envelope["scan"]["file_count"], FILES, "{envelope}");
    let root = saved.root.to_str().unwrap();
    let (code, envelope, took) = answer(&env, &saved.crafted, &caches);
    eprintln!("caches, led back: {took:?}");
    assert_eq!(code, Some(5), "{envelope}");
    assert_eq!(envelope["error"]["code"], "index_corrupt", "{envelope}");
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(message.contains("files row "), "{message}");
    let others: [&[&str]; 8] = [
        &["summary"],
        &["top"],
        &["top", "--files"],
        &["tree"],
        &["by-type"],
        &["stale"],
        &["explain", &format!("{root}/CACHEDIR.TAG")],
        &["scans", "--check"],
    ];
    for args in others {
        let mut args = args.to_vec();
        args.push(&saved.id);
        if args[0] != "scans" {
            args.insert(args.len() - 1, "--scan");
        }
        let (code, envelope, took) = answer(&env, &saved.crafted, &args);
        eprintln!("{args:?}, led back: exit {code:?} in {took:?}");
        match code {
            Some(0) => assert_eq!(envelope["ok"], true, "{args:?}: {envelope}"),
            Some(5) => assert_eq!(
                envelope["error"]["code"], "index_corrupt",
                "{args:?}: {envelope}"
            ),
            _ => panic!("{args:?}: exit {code:?}: {envelope}"),
        }
    }
    // `export` writes no envelope in the formats it writes.
    let csv = saved.crafted.with_extension("csv");
    let export = [
        "export",
        "--format",
        "csv",
        "-o",
        csv.to_str().unwrap(),
        "--scan",
        &saved.id,
    ];
    let (code, _, err, took) = run(&env, &saved.crafted, &export);
    let err = String::from_utf8_lossy(&err);
    eprintln!("{export:?}, led back: exit {code:?} in {took:?}");
    match code {
        Some(0) => {}
        Some(5) => assert!(err.contains("cannot read the index"), "{err}"),
        _ => panic!("{export:?}: exit {code:?}: {err}"),
    }
}

/// Over MCP, `duscope_caches` on that scan answers `index_corrupt` rather
/// than at its deadline, and the calls behind it, which waited for ever
/// behind a verb that never returned, are answered: the session goes on.
#[test]
fn p5_sec_24_the_caches_tool_on_such_a_scan_fails_and_the_next_calls_are_answered() {
    let env = TestEnv::new();
    let saved = saved(&env);
    let calls = [
        call(1, "duscope_caches", &json!({"path": saved.root})),
        call(2, "duscope_summary", &json!({"path": saved.root})),
        call(3, "duscope_scans", &json!({})),
    ];
    let mut child = env
        .cmd()
        .arg("mcp")
        .arg("--index-dir")
        .arg(&saved.crafted)
        .arg("--roots")
        .arg(&saved.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(File::create(saved.crafted.with_extension("mcp.err")).unwrap())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for call in &calls {
        writeln!(stdin, "{call}").unwrap();
    }
    drop(stdin);
    let began = Instant::now();
    let stdout = child.stdout.take().unwrap();
    let (lines, read) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if lines.send((line, began.elapsed())).is_err() {
                break;
            }
        }
    });
    // Each call's response and when it came, until all have or the ceiling
    // passes.
    let mut answered: Vec<(u64, Value, Duration)> = Vec::new();
    while answered.len() < calls.len() {
        let Ok((line, at)) = read.recv_timeout(CEILING.saturating_sub(began.elapsed())) else {
            break;
        };
        let message: Value = serde_json::from_str(&line).unwrap();
        if let Some(id) = message["id"].as_u64() {
            answered.push((id, message, at));
        }
    }
    let status = ended(&mut child, began);
    for (id, _, at) in &answered {
        eprintln!("call {id} answered at {at:?}");
    }
    let result = |id: u64| {
        let Some((_, message, _)) = answered.iter().find(|(n, _, _)| *n == id) else {
            panic!("call {id} not answered within {CEILING:?}: {answered:?}");
        };
        message["result"].clone()
    };
    let caches = result(1);
    assert_eq!(caches["isError"], true, "{caches}");
    let error = &caches["structuredContent"]["error"];
    assert_eq!(error["code"], "index_corrupt", "{error}");
    let summary = result(2);
    assert_eq!(summary["isError"], false, "{summary}");
    let scans = result(3);
    assert_eq!(scans["isError"], false, "{scans}");
    let listed = scans["structuredContent"]["entries"].as_array().unwrap();
    assert!(
        listed.iter().any(|scan| scan["id"] == saved.id.as_str()),
        "{scans}"
    );
    // Its input closed and every call answered, the server ends.
    let status = status.unwrap_or_else(|| panic!("the server did not end within {CEILING:?}"));
    assert_eq!(status.code(), Some(0));
}

/// A 2026-07-28 `tools/call` request.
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
