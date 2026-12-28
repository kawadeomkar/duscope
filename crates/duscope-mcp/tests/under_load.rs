//! P5-MCP-04: the `duscope mcp` binary under a client that sends more than
//! it should or reads less than it should. A client that never reads the
//! server's stderr is still answered, and a sequence of messages as large as
//! a message may be leaves the server within the memory SECURITY.md states.
//!
//! The binary is the one the build put beside this test: `cargo build -p
//! duscope` first, or run the workspace's tests.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

/// How long a test waits for what should come within a second or two
/// before it fails: a bound on a hang, not a measure of speed.
const GIVE_UP: Duration = Duration::from_secs(120);

/// `duscope mcp --roots WORK_DIR` under `env`, every stream piped.
fn server(env: &TestEnv) -> Child {
    env.cmd()
        .arg("mcp")
        .arg("--roots")
        .arg(env.work_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// A client that sends lines the server refuses with a warning each, about
/// 80 bytes of stderr a line and 240 KB in all, more than a pipe and the
/// logger hold between them, and never reads stderr, is answered all the
/// same; once stderr is read, a line says how many records were dropped,
/// and every other record is there.
#[test]
fn p5_mcp_04_a_client_that_never_reads_stderr_is_still_answered() {
    const REFUSED: usize = 3000;
    let env = TestEnv::new();
    let mut child = server(&env);
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (answered, probe) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if line.unwrap().contains(r#""id":"probe""#) {
                answered.send(()).unwrap();
            }
        }
    });
    // Written on a thread: a server that stopped reading would block it.
    let writer = thread::spawn(move || {
        let mut lines = String::new();
        for id in 0..REFUSED {
            writeln!(lines, r#"{{"jsonrpc":"2.0","id":{id},"method":7}}"#).unwrap();
        }
        lines.push_str("{\"jsonrpc\":\"2.0\",\"id\":\"probe\",\"method\":\"ping\"}\n");
        // A write fails once a server that never answered is killed.
        let _ = stdin
            .write_all(lines.as_bytes())
            .and_then(|()| stdin.flush());
        stdin
    });
    if probe.recv_timeout(GIVE_UP).is_err() {
        child.kill().unwrap();
        panic!("the server answered no ping while its stderr was unread");
    }
    let stdin = writer.join().unwrap();
    // Once stderr is read, every record kept comes out, then the count of
    // those dropped.
    let (said, dropped) = mpsc::channel();
    let log = thread::spawn(move || {
        let mut lines = Vec::new();
        for line in BufReader::new(stderr).lines() {
            let line = line.unwrap();
            if line.ends_with("log records: stderr was not read") {
                said.send(line.clone()).unwrap();
            }
            lines.push(line);
        }
        lines
    });
    let line = dropped
        .recv_timeout(GIVE_UP)
        .expect("no line said how many records were dropped");
    drop(stdin);
    assert!(child.wait().unwrap().success());
    let lines = log.join().unwrap();
    let count: usize = line
        .strip_prefix("duscope: warn: dropped ")
        .and_then(|rest| rest.split(' ').next())
        .and_then(|count| count.parse().ok())
        .unwrap_or_else(|| panic!("{line}"));
    let refusal = "duscope: warn: refused a message: invalid request: method must be a string \
                   (-32600)";
    let kept = lines.iter().filter(|line| *line == refusal).count();
    assert!(count > 0 && kept > 0, "{count} dropped, {kept} kept");
    assert_eq!(kept + count, REFUSED, "{lines:?}");
    assert_eq!(lines.last(), Some(&line), "{lines:?}");
}

/// The server's resident memory, in KiB, as `ps` reports it.
fn resident_kib(env: &TestEnv, child: &Child) -> u64 {
    let out = env
        .command("ps")
        .args(["-o", "rss=", "-p", &child.id().to_string()])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim()
        .parse()
        .unwrap_or_else(|e| panic!("ps: {e}: {text:?}"))
}

/// A `tools/call` of `duscope_summary` whose arguments hold `values`, an
/// array's JSON text, at 2026-07-28.
fn call(id: u64, values: &str) -> String {
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"_meta":{meta},"name":"duscope_summary","arguments":{{"a":{values}}}}}}}"#
    )
}

/// Reads answers until the one to `id`.
fn answer(stdout: &mut BufReader<ChildStdout>, id: u64) -> Value {
    loop {
        let mut line = String::new();
        assert!(stdout.read_line(&mut line).unwrap() > 0, "the output ended");
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["id"] == id {
            return message;
        }
    }
}

/// Sends `line` and returns the answer to `id`.
fn exchange(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    line: &str,
    id: u64,
) -> Value {
    stdin.write_all(line.as_bytes()).unwrap();
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    answer(stdout, id)
}

/// The most the server may hold while it reads the messages below, in
/// KiB: SECURITY.md's figure for a sequence of messages at the limit.
const MOST_KIB: u64 = 128 * 1024;

/// One message after another, each answered before the next, of the two
/// costliest shapes, a flat array of zeros and an array of objects of one
/// member (`{"":0}`): lines of 1 MiB of each, past the values a message may
/// hold, which are refused as they are read, and lines of the most values a
/// message may hold, which are taken and answered. The server's resident
/// memory stays within [`MOST_KIB`] throughout and after.
#[test]
fn p5_mcp_04_a_sequence_of_large_messages_leaves_the_server_small() {
    const ROUNDS: u64 = 32;
    let env = TestEnv::new();
    let mut child = server(&env);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    // stderr goes unread: the logger drops what it cannot keep.
    let limit = duscope_mcp::transport::MAX_MESSAGE_BYTES;
    let most = duscope_mcp::jsonrpc::MAX_MESSAGE_VALUES - 16;
    let array = |unit: &str, count: usize| format!("[{}]", vec![unit; count].join(","));
    let room = limit - (call(0, "[]").len() - 2) - 8;
    let shapes = [
        (array("0", room / 2), false),
        (array(r#"{"":0}"#, room / 7), false),
        (array("0", most), true),
        (array(r#"{"":0}"#, most / 2), true),
    ];
    let mut peak = 0;
    let mut id = 0;
    for _ in 0..ROUNDS {
        for (values, taken) in &shapes {
            id += 1;
            let line = call(id, values);
            assert!(line.len() < limit);
            let answered = exchange(&mut stdin, &mut stdout, &line, id);
            if *taken {
                assert_eq!(answered["result"]["isError"], true, "{answered}");
            } else {
                assert_eq!(answered["error"]["code"], -32600, "{answered}");
                assert_eq!(
                    answered["error"]["data"]["max_message_values"], 131_072,
                    "{answered}"
                );
            }
        }
        peak = peak.max(resident_kib(&env, &child));
    }
    let after = resident_kib(&env, &child);
    drop(stdin);
    assert!(child.wait().unwrap().success());
    eprintln!("resident: at most {peak} KiB while answering, {after} KiB after");
    assert!(peak.max(after) < MOST_KIB, "{peak} KiB, then {after} KiB");
}
