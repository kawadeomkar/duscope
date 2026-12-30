//! P5-MCP-04: the `duscope mcp` binary under a client that sends more than
//! it should or reads less than it should. A client that never reads the
//! server's stderr is still answered; a sequence of messages as large as a
//! message may be, and messages at the limits behind a running call and a
//! full queue, leave the server within the memory stated here for a debug
//! build, the build these tests run on (SECURITY.md states a release
//! build's figures).
//!
//! The binary is the one the build put beside this test: `cargo build -p
//! duscope` first, or run the workspace's tests.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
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

/// The resident memory of the process `pid`, in KiB, as `ps` reports it:
/// none once it has ended.
fn resident_kib(env: &TestEnv, pid: u32) -> Option<u64> {
    let out = env
        .command("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// What `work` returns, and the most resident memory the process `pid`
/// held while it ran, in KiB, sampled every 10 ms on a thread of its own:
/// within each message, not only between them.
fn sampled<T>(env: &TestEnv, pid: u32, work: impl FnOnce() -> T) -> (T, u64) {
    /// Ends the sampling however `work` ends, a panic included.
    struct Done<'a>(&'a AtomicBool);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut most = 0;
            while !done.load(Ordering::Relaxed) {
                most = most.max(resident_kib(env, pid).unwrap_or(0));
                thread::sleep(Duration::from_millis(10));
            }
            most
        });
        let out = {
            let _done = Done(&done);
            work()
        };
        (out, sampler.join().unwrap())
    })
}

/// The protocol's members of a request's `_meta` at 2026-07-28, as JSON
/// text without its closing brace, for a caller to add members to.
fn meta_open() -> String {
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    })
    .to_string();
    meta[..meta.len() - 1].to_owned()
}

/// A `tools/call` of `duscope_summary` whose arguments hold `values`, an
/// array's JSON text, at 2026-07-28: eleven values and five objects beside
/// those `values` holds.
fn call(id: u64, values: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"_meta":{}}},"name":"duscope_summary","arguments":{{"a":{values}}}}}}}"#,
        meta_open()
    )
}

/// An array of `count` units, as JSON text.
fn array(unit: &str, count: usize) -> String {
    format!("[{}]", vec![unit; count].join(","))
}

/// `depth` objects of one member, each but the innermost holding the next,
/// around a zero: `{"":{"":0}}` for 2.
fn chain(depth: usize) -> String {
    format!("{}0{}", r#"{"":"#.repeat(depth), "}".repeat(depth))
}

/// The arrays the messages below hold: as many of each unit as a line of
/// 1 MiB takes, past a message's limits, and as many as its limits take,
/// with room for the request around them; each with whether the message
/// holding it is taken. The units are the costliest a message may hold
/// for its values (zeros, by the slots of an array) and for its objects
/// (`{"":"a"}`, and chains of 100 objects of one member, the costliest
/// before objects had a limit of their own).
fn shapes() -> Vec<(String, bool)> {
    let limit = duscope_mcp::transport::MAX_MESSAGE_BYTES;
    let values = duscope_mcp::jsonrpc::MAX_MESSAGE_VALUES - 16;
    let objects = duscope_mcp::jsonrpc::MAX_MESSAGE_OBJECTS - 8;
    let room = limit - (call(0, "[]").len() - 2) - 8;
    let chain = chain(100);
    vec![
        (array("0", room / 2), false),
        (array(r#"{"":"a"}"#, room / 9), false),
        (array(&chain, room / (chain.len() + 1)), false),
        (array("0", values), true),
        (array(r#"{"":"a"}"#, values / 2), true),
        (array(&chain, objects / 100), true),
    ]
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

/// Whether `answered` refuses a message past its limits, naming both.
fn past_the_limits(answered: &Value) -> bool {
    answered["error"]["code"] == -32600
        && answered["error"]["data"]
            == json!({"max_message_values": 131_072, "max_message_objects": 65_536})
}

/// The most a debug build of the server may hold while it reads the
/// messages below one after another, in KiB.
const MOST_KIB: u64 = 128 * 1024;

/// One message after another, each answered before the next, of each of
/// [`shapes`]: those past the limits are refused as they are read, and the
/// others taken and answered. The server's resident memory, sampled within
/// each message, stays within [`MOST_KIB`] throughout and after.
#[test]
fn p5_mcp_04_a_sequence_of_large_messages_leaves_the_server_small() {
    const ROUNDS: u64 = 32;
    let env = TestEnv::new();
    let mut child = server(&env);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    // stderr goes unread: the logger drops what it cannot keep.
    let limit = duscope_mcp::transport::MAX_MESSAGE_BYTES;
    let shapes = shapes();
    let ((), peak) = sampled(&env, child.id(), || {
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
                    assert!(past_the_limits(&answered), "{answered}");
                }
            }
        }
    });
    let after = resident_kib(&env, child.id()).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    eprintln!("resident: at most {peak} KiB while answering, {after} KiB after");
    assert!(peak.max(after) < MOST_KIB, "{peak} KiB, then {after} KiB");
}

/// The most a debug build of the server may hold with a running call, a
/// full queue and messages answered busy behind them, in KiB.
const BUSY_MOST_KIB: u64 = 192 * 1024;

/// A query that runs until the deadline a query has, 5 s.
const ENDLESS: &str =
    "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT max(x) FROM n";

/// What the server holds at most: a running call whose message holds the
/// most objects a message may (in its `_meta`, which the call ignores), a
/// queue holding about the most bytes it may, and 64 messages more at the
/// limits, each read in full, then answered busy. Its resident memory,
/// sampled throughout, stays within [`BUSY_MOST_KIB`].
#[test]
fn p5_mcp_04_a_running_call_a_full_queue_and_busy_messages_leave_the_server_small() {
    const BUSY: u64 = 64;
    let env = TestEnv::new();
    let mut child = server(&env);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let scan = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        },
        "name": "duscope_scan", "arguments": {"root": env.work_dir()}}});
    let scanned = exchange(&mut stdin, &mut stdout, &scan.to_string(), 1);
    assert_eq!(scanned["result"]["isError"], false, "{scanned}");
    let objects = duscope_mcp::jsonrpc::MAX_MESSAGE_OBJECTS - 8;
    let running = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"_meta":{},"x":{}}},"name":"duscope_query","arguments":{}}}}}"#,
        meta_open(),
        array(&chain(100), objects / 100),
        json!({ "sql": ENDLESS }),
    );
    // About 680 bytes an object by the queue's measure: 32 MiB in all.
    let queued = call(3, &array(r#"{"":0}"#, 48_000));
    let shapes = shapes();
    let most: Vec<_> = shapes.iter().filter(|(_, taken)| *taken).collect();
    let busy: Vec<_> = (0..BUSY)
        .map(|n| call(100 + n, &most[usize::try_from(n).unwrap() % most.len()].0))
        .collect();
    let (sent, received) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in stdout.lines() {
            let message: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if sent.send(message).is_err() {
                break;
            }
        }
    });
    let (answered, peak) = sampled(&env, child.id(), || {
        for line in [&running, &queued].into_iter().chain(&busy) {
            stdin.write_all(line.as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
            stdin.flush().unwrap();
            if line == &running {
                // The worker takes the call before the next is read.
                thread::sleep(Duration::from_millis(300));
            }
        }
        let mut answered = Vec::new();
        while answered.len() < 2 + busy.len() {
            answered.push(received.recv_timeout(GIVE_UP).expect("an answer"));
        }
        answered
    });
    drop(stdin);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
    let to = |id: u64| answered.iter().find(|answer| answer["id"] == id).unwrap();
    assert!(to(2).get("result").is_some(), "{}", to(2));
    assert_eq!(to(3)["result"]["isError"], true, "{}", to(3));
    let refused = answered
        .iter()
        .filter(|answer| answer["error"]["code"] == -31000)
        .count();
    eprintln!("{refused} of {BUSY} answered busy; resident: at most {peak} KiB");
    assert!(refused * 2 >= busy.len(), "{refused} answered busy");
    assert!(peak < BUSY_MOST_KIB, "{peak} KiB");
}
