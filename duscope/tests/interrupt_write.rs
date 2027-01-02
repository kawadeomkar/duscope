//! P5-CORE-07: Ctrl-C, and an MCP tool call's cancellation or deadline,
//! stop the index write that follows a scan's walk. The process exits 130
//! with `scan`'s one line on stderr, the output already written stands, and
//! neither the index nor its temporary file is left.
//!
//! `DUSCOPE_TEST_SLOW_WRITE_MS` holds the write, inside its first statement
//! long enough to reach the progress handler, until it is stopped or the
//! time is up: the tests wait for the temporary file, which the write
//! creates first, and stop it there.
//!
//! P5-CORE-09: `import`, which reads its tree from a file or stdin rather
//! than walking one, stops as `scan` does: Ctrl-C while it reads ends the
//! process at once, Ctrl-C after it stops the write, and Ctrl-C once the
//! index has its name leaves the save to finish.
//!
//! P5-MCP-05: SIGTERM and SIGHUP stop a save as Ctrl-C does, and the process
//! then ends by them; under MCP the call is answered first. A temporary file
//! a killed write left is removed by the next save, or the next server.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

/// How long a test waits for a state before it fails.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long the slowed write would hold: far longer than a stopped one
/// takes to end.
const HOLD_MS: &str = "120000";

/// A tree of `files` files under the work directory, canonical: rows
/// enough for the write's statements to reach its progress handler.
fn tree(env: &TestEnv, files: usize) -> PathBuf {
    let root = env.work_dir().canonicalize().unwrap().join("tree");
    for dir in 0..files.div_ceil(100) {
        let dir = root.join(format!("d{dir:02}"));
        std::fs::create_dir_all(&dir).unwrap();
    }
    for n in 0..files {
        let name = format!("d{:02}/file-with-a-longer-name-{n:05}", n / 100);
        std::fs::write(root.join(name), b"x").unwrap();
    }
    root
}

/// The names under the index directory's `scans`, sorted.
fn scans(env: &TestEnv) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(env.index_dir().join("scans"))
        .map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Waits until the write has started: its temporary file is there.
fn wait_for_the_write(env: &TestEnv, child: &mut Child) {
    let started = Instant::now();
    while !scans(env)
        .iter()
        .any(|name| name.contains(".db.tmp-") && !name.ends_with(".lock"))
    {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("the process ended before its write began: {status}");
        }
        assert!(
            started.elapsed() < PATIENCE,
            "no temporary file: {:?}",
            scans(env)
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn interrupt(child: &Child) {
    let sent = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
}

#[test]
fn p5_core_07_ctrl_c_during_the_write_exits_130_and_leaves_nothing() {
    let env = TestEnv::new();
    let root = tree(&env, 300);
    let mut child = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json"])
        .env("DUSCOPE_TEST_SLOW_WRITE_MS", HOLD_MS)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_the_write(&env, &mut child);
    interrupt(&child);
    let signalled = Instant::now();
    let out = child.wait_with_output().unwrap();
    let took = signalled.elapsed();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(130), "{stderr}");
    // Stopped where it was held, not after the hold.
    assert!(took < PATIENCE, "exit took {took:?}");
    interrupted_alone(&stderr);
    // The output stands, as for a write that fails: it was out before the
    // write began.
    let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["ok"], true, "{envelope}");
    assert_eq!(envelope["scan"]["file_count"], 300);
    assert_eq!(scans(&env), Vec::<String>::new(), "no .db, no .db.tmp-*");
}

/// What stderr holds after a write stopped by Ctrl-C: the footer the
/// output wrote for people (where a verb names the id it is saving, the id
/// names no file, as after a write that failed), then `scan`'s one line, and
/// nothing else of the write.
fn interrupted_alone(stderr: &str) {
    assert_eq!(
        stderr.lines().last(),
        Some("duscope: interrupted"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("interrupted").count(), 1, "{stderr}");
    assert!(!stderr.contains("cannot write"), "{stderr}");
}

/// Ctrl-C once the walk is over: here, while the output of `top` on a path
/// no scan has saved, which scans it and saves the scan before its rows,
/// waits on a full pipe. The save is done, and stands: as after a rename
/// (`p5_core_09_ctrl_c_after_import_s_rename_keeps_the_scan`), the signal
/// changes nothing, and nothing of the write is left.
#[test]
fn p5_core_07_ctrl_c_after_the_save_exits_0_and_keeps_the_scan() {
    let env = TestEnv::new();
    let root = tree(&env, 3_000);
    let mut child = env
        .cmd()
        .args(["top", "--files", "--all", "--format", "ndjson"])
        .arg(&root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    // The header: the walk is over and the output under way. Its rows
    // (about a megabyte) fill the pipe, and the process waits there.
    let mut header = String::new();
    stdout.read_line(&mut header).unwrap();
    assert!(header.starts_with("{\"type\":\"scan\""), "{header}");
    thread::sleep(Duration::from_millis(200));
    // Saved before its rows: the index alone, no temporary or lock file.
    let saved = scans(&env);
    assert!(
        matches!(saved.as_slice(), [db] if Path::new(db).extension().is_some_and(|e| e == "db")),
        "the scan was not saved before its rows: {saved:?}"
    );
    interrupt(&child);
    let mut rest = Vec::new();
    stdout.read_to_end(&mut rest).unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0), "{stderr}");
    assert!(!stderr.contains("interrupted"), "{stderr}");
    // The output was written whole: every row, then the trailer.
    let lines: Vec<Value> = String::from_utf8(rest)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let trailer = lines.last().unwrap();
    assert_eq!(trailer["type"], "end", "{trailer}");
    assert_eq!(trailer["returned_count"], 3_000, "{trailer}");
    // The saved scan stands, whole: no journal, WAL or temporary file
    // beside it, and `top` reads it.
    assert_eq!(scans(&env), saved, "only the saved scan");
    let id = saved[0].strip_suffix(".db").unwrap();
    let read = env
        .cmd()
        .args(["top", "--files", "--json", "--scan", id])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(read.status.code(), Some(0), "{read:?}");
    let envelope: Value = serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(envelope["scan"]["id"], id, "{envelope}");
    assert_eq!(envelope["scan"]["file_count"], 3_000, "{envelope}");
}

/// `duscope mcp` with its write slowed, and what it wrote, line by line.
struct Server {
    child: Child,
    stdin: std::process::ChildStdin,
    lines: mpsc::Receiver<Value>,
}

impl Server {
    fn start(env: &TestEnv, root: &Path, vars: &[(&str, &str)]) -> Server {
        let mut child = env
            .cmd()
            .arg("mcp")
            .arg("--roots")
            .arg(root)
            .env("DUSCOPE_TEST_SLOW_WRITE_MS", HOLD_MS)
            .envs(vars.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout: ChildStdout = child.stdout.take().unwrap();
        let (sent, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if sent.send(serde_json::from_str(&line).unwrap()).is_err() {
                    return;
                }
            }
        });
        Server {
            child,
            stdin,
            lines,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").unwrap();
    }

    /// The response to request `id`, and the messages before it.
    fn response(&self, id: u64) -> (Value, Vec<Value>) {
        let mut before = Vec::new();
        loop {
            let message = self
                .lines
                .recv_timeout(PATIENCE)
                .unwrap_or_else(|e| panic!("no response to {id} ({e}): {before:#?}"));
            if message["id"] == id {
                return (message, before);
            }
            before.push(message);
        }
    }

    /// Closes the server's input and waits for it to exit 0.
    fn finish(mut self) {
        drop(self.stdin);
        let status = self.child.wait().unwrap();
        assert_eq!(status.code(), Some(0));
    }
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

/// `duscope_scans`, which runs once the call before it has returned: what
/// it lists.
fn listed(server: &mut Server, id: u64) -> (Value, Vec<Value>) {
    server.send(&call(id, "duscope_scans", &json!({})));
    let (response, before) = server.response(id);
    (
        response["result"]["structuredContent"]["entries"].clone(),
        before,
    )
}

#[test]
fn p5_core_07_a_tool_call_cancelled_during_its_write_saves_nothing() {
    let env = TestEnv::new();
    let root = tree(&env, 300);
    let mut server = Server::start(&env, &root, &[]);
    server.send(&call(1, "duscope_scan", &json!({"root": root})));
    wait_for_the_write(&env, &mut server.child);
    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 1},
    }));
    let cancelled = Instant::now();
    let (entries, before) = listed(&mut server, 2);
    // The cancelled call is owed no response, and got none; the next call
    // ran once the scan's verb had returned, long before the write's hold.
    assert!(
        before.iter().all(|message| message["id"] != 1),
        "{before:#?}"
    );
    assert!(cancelled.elapsed() < PATIENCE, "{:?}", cancelled.elapsed());
    assert_eq!(entries, json!([]));
    assert_eq!(scans(&env), Vec::<String>::new(), "no .db, no .db.tmp-*");
    server.finish();
}

#[test]
fn p5_core_07_a_tool_call_past_its_deadline_during_its_write_saves_nothing() {
    let env = TestEnv::new();
    let root = tree(&env, 300);
    let mut server = Server::start(&env, &root, &[("DUSCOPE_TEST_MCP_DEADLINE_MS", "5000")]);
    server.send(&call(1, "duscope_scan", &json!({"root": root})));
    wait_for_the_write(&env, &mut server.child);
    // Answered at the deadline, while the write is held.
    let (response, _) = server.response(1);
    let result = &response["result"];
    assert_eq!(result["isError"], true, "{response}");
    assert_eq!(
        result["structuredContent"]["error"]["code"], "deadline_exceeded",
        "{response}"
    );
    let (entries, _) = listed(&mut server, 2);
    assert_eq!(entries, json!([]));
    assert_eq!(scans(&env), Vec::<String>::new(), "no .db, no .db.tmp-*");
    server.finish();
}

/// An ncdu export of a root, `/srv/imported`, holding `files` files. Cut
/// after its last file when `whole` is false, the root's array and the
/// export's still open, as ncdu leaves its output while it writes it.
fn ncdu_export(files: usize, whole: bool) -> String {
    let mut export = String::from(
        "[1,2,{\"progname\":\"ncdu\",\"progver\":\"2.4\",\"timestamp\":2114380800},\n\
         [{\"name\":\"/srv/imported\",\"asize\":4096,\"dsize\":4096,\"mtime\":2114380000}",
    );
    for n in 0..files {
        write!(
            export,
            ",\n{{\"name\":\"file-with-a-longer-name-{n:06}\",\"asize\":1,\"dsize\":4096,\
             \"mtime\":2114370000}}"
        )
        .unwrap();
    }
    if whole {
        export.push_str("]]\n");
    }
    export
}

/// An export of `files` files, whole, in the work directory.
fn export_file(env: &TestEnv, files: usize) -> PathBuf {
    let file = env.work_dir().join("export.json");
    std::fs::write(&file, ncdu_export(files, true)).unwrap();
    file
}

/// How `child` exited, within [`PATIENCE`]; past it the child is killed
/// and the test fails.
fn exited(child: &mut Child) -> ExitStatus {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if started.elapsed() > PATIENCE {
            let _ = child.kill();
            panic!("still running {PATIENCE:?} after the signal");
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Ctrl-C while `import` reads its tree, from a pipe its producer still
/// holds open, so the read alone would never end: the process ends at once,
/// as during a scan's walk, and nothing has been written.
#[test]
fn p5_core_09_ctrl_c_while_import_reads_exits_130_and_leaves_nothing() {
    let env = TestEnv::new();
    let mut child = env
        .cmd()
        .args(["import", "-", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // More than a pipe and the reader's buffers hold (64 KiB by default on
    // both systems, 1 MiB on a kernel with 64 KiB pages): once it is in,
    // the import has read most of it, and is reading.
    let export = ncdu_export(32_768, false);
    assert!(export.len() > 2 << 20, "{}", export.len());
    stdin.write_all(export.as_bytes()).unwrap();
    interrupt(&child);
    let status = exited(&mut child);
    drop(stdin);
    let mut stdout = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(status.code(), Some(130), "{status}: {stderr}");
    // `scan`'s one line, and in --json mode no envelope.
    assert_eq!(stderr, "duscope: interrupted\n");
    assert_eq!(String::from_utf8_lossy(&stdout), "");
    assert_eq!(scans(&env), Vec::<String>::new(), "no .db, no .db.tmp-*");
}

/// Ctrl-C while `import` saves the tree it read: the write stops, and the
/// envelope already written stands, as for `scan --save`.
#[test]
fn p5_core_09_ctrl_c_during_import_s_write_exits_130_and_leaves_nothing() {
    let env = TestEnv::new();
    let file = export_file(&env, 300);
    let mut child = env
        .cmd()
        .arg("import")
        .arg(&file)
        .arg("--json")
        .env("DUSCOPE_TEST_SLOW_WRITE_MS", HOLD_MS)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_the_write(&env, &mut child);
    interrupt(&child);
    let signalled = Instant::now();
    let out = child.wait_with_output().unwrap();
    let took = signalled.elapsed();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(130), "{}: {stderr}", out.status);
    assert!(took < PATIENCE, "exit took {took:?}");
    interrupted_alone(&stderr);
    let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["ok"], true, "{envelope}");
    assert_eq!(envelope["query"]["command"], "import", "{envelope}");
    assert_eq!(envelope["scan"]["file_count"], 300, "{envelope}");
    assert_eq!(scans(&env), Vec::<String>::new(), "no .db, no .db.tmp-*");
}

/// Waits until the write has given the index its name; the name.
fn wait_for_the_index(env: &TestEnv, child: &mut Child) -> String {
    let started = Instant::now();
    loop {
        let names = scans(env);
        // `<id>.db`; a temporary file's extension is `tmp-<pid>`.
        if let Some(name) = names
            .iter()
            .find(|name| Path::new(name).extension().is_some_and(|ext| ext == "db"))
        {
            return name.clone();
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("the process ended before its index had its name: {status}");
        }
        assert!(started.elapsed() < PATIENCE, "no index: {names:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Fills `stderr`, the process's stderr, with empty lines until a write
/// would block, whatever it holds: in blocks, then a byte at a time, so
/// that no line of the process fits. Non-blocking only meanwhile, since the
/// process shares the flag; it writes nothing while its write is held.
fn fill(stderr: &UnixStream) {
    stderr.set_nonblocking(true).unwrap();
    let mut writer = stderr;
    for block in [&[b'\n'; 4096][..], b"\n"] {
        loop {
            match writer.write(block) {
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("cannot fill stderr: {e}"),
            }
        }
    }
    stderr.set_nonblocking(false).unwrap();
}

/// Ctrl-C once the import's index has its name: the save is done, and
/// finishes. The process is held after the rename, where it says `saved as`
/// (outside JSON) on a stderr the test filled while the write was held: a
/// socket, which says when it is full, rather than a pipe, whose size
/// differs between systems and page sizes.
#[test]
fn p5_core_09_ctrl_c_after_import_s_rename_keeps_the_scan() {
    let env = TestEnv::new();
    let file = export_file(&env, 300);
    let (mut stderr, writer) = UnixStream::pair().unwrap();
    let mut child = env
        .cmd()
        .arg("import")
        .arg(&file)
        .arg("--plain")
        .env("DUSCOPE_TEST_SLOW_WRITE_MS", "2000")
        .stdout(Stdio::null())
        .stderr(OwnedFd::from(writer.try_clone().unwrap()))
        .spawn()
        .unwrap();
    wait_for_the_write(&env, &mut child);
    fill(&writer);
    drop(writer);
    assert!(
        scans(&env).iter().all(|name| name.contains(".db.tmp-")),
        "the hold ended while stderr was filled: {:?}",
        scans(&env)
    );
    let saved = wait_for_the_index(&env, &mut child);
    thread::sleep(Duration::from_millis(100));
    assert!(
        child.try_wait().unwrap().is_none(),
        "the process ended before the signal: it was not held after the rename"
    );
    interrupt(&child);
    let mut text = Vec::new();
    stderr.read_to_end(&mut text).unwrap();
    let status = child.wait().unwrap();
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(status.code(), Some(0), "{status}: {lines:#?}");
    let id = saved.strip_suffix(".db").unwrap();
    assert!(
        lines
            .last()
            .is_some_and(|line| line.starts_with(&format!("saved as {id} ("))),
        "{lines:#?}"
    );
    assert!(!text.contains("interrupted"), "{lines:#?}");
    assert_eq!(scans(&env), vec![saved.clone()]);
    // The saved scan is whole: `scans` reads it.
    let out = env.cmd().args(["scans", "--json"]).output().unwrap();
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    let entries = listed["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{listed}");
    assert_eq!(entries[0]["id"], id, "{listed}");
    assert_eq!(entries[0]["source"], "import:ncdu", "{listed}");
    assert_eq!(entries[0]["file_count"], 300, "{listed}");
}

// P5-MCP-05: from the temporary file's creation to the rename, SIGINT,
// SIGTERM and SIGHUP each stop the save, which removes its file; then
// SIGINT exits 130, and SIGTERM and SIGHUP end the process as their default
// action does (a shell's 143 and 129), for every verb that saves and for
// `duscope_scan`, whose call is answered `interrupted` before the server
// ends. And a write a kill cut short leaves its file no longer than the next
// save, or the next server.

/// The signals a save takes: `kill`'s name for each, and its number.
const SIGNALS: [(&str, i32); 3] = [("INT", 2), ("TERM", 15), ("HUP", 1)];

/// Sends `child`, which the test started, the signal `kill` names `name`.
fn signal(child: &Child, name: &str) {
    let sent = Command::new("kill")
        .args([&format!("-{name}"), &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
}

/// Whether `status` is the end the signal `name` (number `number`) asks
/// for: exit 130 for SIGINT, else the signal itself.
fn ended_by(status: ExitStatus, name: &str, number: i32) -> bool {
    use std::os::unix::process::ExitStatusExt;
    if name == "INT" {
        status.code() == Some(130)
    } else {
        status.signal() == Some(number)
    }
}

/// Runs `args` with the write held, sends the signal `name` once the write
/// has begun, and checks the process ended as it asks, saying it was
/// interrupted, with nothing of the write left: `before`, the names under
/// `scans` the test saved first, are all there is. What stdout held.
fn stopped_save(
    env: &TestEnv,
    args: &[&std::ffi::OsStr],
    name: &str,
    number: i32,
    before: &[String],
) -> Vec<u8> {
    let mut child = env
        .cmd()
        .args(args)
        .env("DUSCOPE_TEST_SLOW_WRITE_MS", HOLD_MS)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_the_write(env, &mut child);
    signal(&child, name);
    let signalled = Instant::now();
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        ended_by(out.status, name, number),
        "SIG{name}: {:?}: {stderr}",
        out.status
    );
    assert!(
        signalled.elapsed() < PATIENCE,
        "SIG{name}: the hold ran out"
    );
    interrupted_alone(&stderr);
    assert_eq!(scans(env), before, "SIG{name}: no new .db, no .db.tmp-*");
    out.stdout
}

#[test]
fn p5_mcp_05_a_signal_during_scan_save_s_write_ends_it_and_leaves_nothing() {
    for (name, number) in SIGNALS {
        let env = TestEnv::new();
        let root = tree(&env, 300);
        let stdout = stopped_save(
            &env,
            &[
                "scan".as_ref(),
                root.as_os_str(),
                "--save".as_ref(),
                "--json".as_ref(),
            ],
            name,
            number,
            &[],
        );
        // The output stands: it was out before the write began.
        let envelope: Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(envelope["ok"], true, "SIG{name}: {envelope}");
        assert_eq!(envelope["scan"]["file_count"], 300, "SIG{name}");
    }
}

#[test]
fn p5_mcp_05_a_signal_during_rescan_s_write_ends_it_and_leaves_nothing() {
    for (name, number) in SIGNALS {
        let env = TestEnv::new();
        let root = tree(&env, 300);
        let saved = env
            .cmd()
            .arg("scan")
            .arg(&root)
            .arg("--save")
            .output()
            .unwrap();
        assert!(saved.status.success(), "{saved:?}");
        let before = scans(&env);
        assert_eq!(before.len(), 1, "{before:?}");
        stopped_save(
            &env,
            &["rescan".as_ref(), root.as_os_str(), "--json".as_ref()],
            name,
            number,
            &before,
        );
    }
}

#[test]
fn p5_mcp_05_a_signal_during_import_s_write_ends_it_and_leaves_nothing() {
    for (name, number) in SIGNALS {
        let env = TestEnv::new();
        let file = export_file(&env, 300);
        let stdout = stopped_save(
            &env,
            &["import".as_ref(), file.as_os_str(), "--json".as_ref()],
            name,
            number,
            &[],
        );
        let envelope: Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(
            envelope["query"]["command"], "import",
            "SIG{name}: {envelope}"
        );
    }
}

/// A verb given a path no saved scan holds scans it, saves the scan, then
/// prints its rows: the save stops as `scan --save`'s does, before anything
/// was printed.
#[test]
fn p5_mcp_05_a_signal_during_the_save_of_a_verb_given_a_path_ends_it_and_leaves_nothing() {
    for (name, number) in SIGNALS {
        let env = TestEnv::new();
        let root = tree(&env, 300);
        let stdout = stopped_save(
            &env,
            &["top".as_ref(), root.as_os_str(), "--json".as_ref()],
            name,
            number,
            &[],
        );
        assert!(
            stdout.is_empty(),
            "SIG{name}: {}",
            String::from_utf8_lossy(&stdout)
        );
    }
}

/// A signal while `duscope_scan`'s save is held: the call is answered
/// `interrupted`, its save having removed its file, and then the server
/// ends as the signal asks.
#[test]
fn p5_mcp_05_a_signal_during_duscope_scan_s_write_answers_the_call_then_ends_the_server() {
    for (name, number) in SIGNALS {
        let env = TestEnv::new();
        let root = tree(&env, 300);
        let mut server = Server::start(&env, &root, &[]);
        server.send(&call(1, "duscope_scan", &json!({"root": root})));
        wait_for_the_write(&env, &mut server.child);
        signal(&server.child, name);
        let (response, _) = server.response(1);
        let result = &response["result"];
        assert_eq!(result["isError"], true, "SIG{name}: {response}");
        assert_eq!(
            result["structuredContent"]["error"]["code"], "interrupted",
            "SIG{name}: {response}"
        );
        let status = exited(&mut server.child);
        assert!(ended_by(status, name, number), "SIG{name}: {status:?}");
        assert_eq!(
            scans(&env),
            Vec::<String>::new(),
            "SIG{name}: no .db, no .db.tmp-*"
        );
    }
}

/// The files of the writes in `env`'s index directory: their temporary
/// files, and the lock files beside them.
fn temporaries(env: &TestEnv) -> Vec<String> {
    scans(env)
        .into_iter()
        .filter(|name| name.contains(".db.tmp-"))
        .collect()
}

/// Whether `files`, sorted, are those of one write: its temporary file and
/// its lock file, `<temporary>.lock`.
fn one_write(files: &[String]) -> bool {
    matches!(files, [temporary, lock] if *lock == format!("{temporary}.lock"))
}

#[test]
fn p5_mcp_05_a_save_after_a_write_killed_before_its_rename_leaves_no_temporary() {
    let env = TestEnv::new();
    let root = tree(&env, 40);
    let killed = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json"])
        .env("DUSCOPE_TEST_KILL_BEFORE_RENAME", "1")
        .output()
        .unwrap();
    assert!(!killed.status.success(), "{killed:?}");
    assert!(one_write(&temporaries(&env)), "{:?}", scans(&env));
    let saved = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert!(saved.status.success(), "{saved:?}");
    assert_eq!(temporaries(&env), Vec::<String>::new(), "{:?}", scans(&env));
    assert_eq!(scans(&env).len(), 1, "{:?}", scans(&env));
}

/// A server killed during `duscope_scan`'s write leaves its temporary file
/// and its lock file; the next server removes them as it starts.
#[test]
fn p5_mcp_05_a_server_killed_during_a_write_leaves_no_temporary_once_the_next_has_started() {
    let env = TestEnv::new();
    let root = tree(&env, 40);
    let mut server = Server::start(
        &env,
        &root,
        &[
            ("DUSCOPE_TEST_KILL_BEFORE_RENAME", "1"),
            ("DUSCOPE_TEST_SLOW_WRITE_MS", "0"),
        ],
    );
    server.send(&call(1, "duscope_scan", &json!({"root": root})));
    let status = exited(&mut server.child);
    assert!(!status.success(), "{status:?}");
    assert!(one_write(&temporaries(&env)), "{:?}", scans(&env));
    let mut server = Server::start(&env, &root, &[("DUSCOPE_TEST_SLOW_WRITE_MS", "0")]);
    let (entries, _) = listed(&mut server, 1);
    assert_eq!(entries, json!([]));
    assert_eq!(temporaries(&env), Vec::<String>::new(), "{:?}", scans(&env));
    server.finish();
}

// P5-MCP-05: a save makes a lock file beside its temporary file,
// `<temporary>.lock`, which SQLite never opens, and holds an exclusive lock
// on it from before the temporary file is made until after it is renamed or
// removed. A sweep, a save's or `scans --prune`'s, keeps a write's files
// while that lock is held, whatever the writer's process id or the files'
// age says: a writer in another PID namespace, or on another system sharing
// the index directory, is not taken for gone. Files no lock holds, a
// temporary file without a lock file as an earlier duscope's writer leaves
// one included, are judged by the writer's process id and their age alone,
// and a sweep removes a write's temporary file first, then its lock file.
// `DUSCOPE_TEST_LOCK_PAUSE_MS` holds a save between making its lock file and
// locking it, and a sweep between its look at a lock file and removing that
// write's files, so that a test can run the one in the other's window.

/// `file`'s modification time set `age` back.
fn age(file: &Path, age: Duration) {
    std::fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - age)
        .unwrap();
}

/// Whether `file` is there and a process holds a lock on it that a shared
/// lock waits on.
fn locked(file: &Path) -> bool {
    std::fs::File::open(file).is_ok_and(|file| {
        matches!(
            file.try_lock_shared(),
            Err(std::fs::TryLockError::WouldBlock)
        )
    })
}

/// The id of a process the test started, which has ended: no process here
/// has it, as a writer's id in another PID namespace or on another system.
fn gone_pid() -> u32 {
    let mut gone = Command::new("true").spawn().unwrap();
    let pid = gone.id();
    gone.wait().unwrap();
    pid
}

/// `scan --save` of `root`, run to its end.
fn save(env: &TestEnv, root: &Path) -> std::process::Output {
    env.cmd()
        .arg("scan")
        .arg(root)
        .args(["--save", "--json"])
        .output()
        .unwrap()
}

/// The files of a write named `temporary` in `env`'s index directory: its
/// temporary file and its lock file, made, as a writer gone or still at
/// work would leave them, aged `age_of`.
fn write_files(env: &TestEnv, temporary: &str, age_of: Duration) -> (PathBuf, PathBuf) {
    let scans = env.index_dir().join("scans");
    std::fs::create_dir_all(&scans).unwrap();
    let file = scans.join(temporary);
    let lock = scans.join(format!("{temporary}.lock"));
    std::fs::write(&file, b"half an index").unwrap();
    std::fs::write(&lock, b"").unwrap();
    age(&file, age_of);
    age(&lock, age_of);
    (file, lock)
}

/// A lock on `file`, held until the result is dropped, as a writer holds
/// its lock file's.
fn hold_lock(file: &Path) -> std::fs::File {
    let held = std::fs::File::options()
        .read(true)
        .write(true)
        .open(file)
        .unwrap();
    held.lock().unwrap();
    held
}

/// Waits, within [`PATIENCE`], until no process holds the lock of `file`
/// that the test let go. The lock goes with the last descriptor of the
/// open that took it, and a child that another test started while the
/// lock was held has a copy of that descriptor until its program starts.
fn let_go(file: &Path) {
    let started = Instant::now();
    while locked(file) {
        assert!(
            started.elapsed() < PATIENCE,
            "{} still locked {PATIENCE:?} after the test let its lock go",
            file.display()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

/// `scans --prune --json` run to its end within [`PATIENCE`], and the rows
/// it removed, as (kind, path).
fn prune(env: &TestEnv) -> Vec<(String, String)> {
    let mut child = env
        .cmd()
        .args(["scans", "--prune", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > PATIENCE {
            let _ = child.kill();
            panic!("scans --prune still running after {PATIENCE:?}");
        }
        thread::sleep(Duration::from_millis(5));
    }
    pruned_rows(&child.wait_with_output().unwrap())
}

/// The rows a `scans --prune --json` that succeeded removed, as (kind,
/// path).
fn pruned_rows(out: &std::process::Output) -> Vec<(String, String)> {
    assert!(out.status.success(), "{out:?}");
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["kind"].as_str().unwrap().to_owned(),
                row["path"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// A removed row of `scans --prune`'s: a write's file at `path`.
fn removed(path: &Path) -> (String, String) {
    ("temporary".to_owned(), path.to_str().unwrap().to_owned())
}

/// Two saves into one index directory, the first stopped in its write
/// (SIGSTOP, as a suspended writer is) once it holds its lock file's lock,
/// its files aged two days: the second's sweep keeps them by that lock
/// alone, as the first's process id runs and their age says they are
/// stray, and both scans are saved once the first goes on. The lock is on
/// the lock file, never on the temporary file `SQLite` opens.
#[test]
fn p5_mcp_05_two_saves_into_one_index_directory_both_save_the_held_write_s_files_kept() {
    let env = TestEnv::new();
    let root = tree(&env, 40);
    let mut held = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json"])
        .env("DUSCOPE_TEST_SLOW_WRITE_MS", "2000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_the_write(&env, &mut held);
    let folder = env.index_dir().join("scans");
    let started = Instant::now();
    let (file, lock) = loop {
        let names = temporaries(&env);
        if one_write(&names) && locked(&folder.join(&names[1])) {
            break (folder.join(&names[0]), folder.join(&names[1]));
        }
        if started.elapsed() > PATIENCE || held.try_wait().unwrap().is_some() {
            let _ = held.kill();
            panic!("the write held no lock on its lock file: {names:?}");
        }
        thread::sleep(Duration::from_millis(5));
    };
    let temporary_locked = locked(&file);
    signal(&held, "STOP");
    age(&file, Duration::from_secs(2 * 86_400));
    age(&lock, Duration::from_secs(2 * 86_400));
    let other = save(&env, &root.join("d00"));
    let kept = file.exists() && lock.exists();
    signal(&held, "CONT");
    let out = held.wait_with_output().unwrap();
    assert!(!temporary_locked, "the write locked its temporary file");
    assert!(other.status.success(), "{other:?}");
    assert!(
        kept,
        "the second save's sweep removed the held write's files"
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(temporaries(&env), Vec::<String>::new());
    let saved = scans(&env);
    assert_eq!(saved.len(), 2, "{saved:?}");
    assert!(
        saved
            .iter()
            .all(|name| Path::new(name).extension().is_some_and(|ext| ext == "db")),
        "{saved:?}"
    );
}

/// A write's files named for a process id no process here has, two days
/// old, kept while a process holds the lock of its lock file: by a save's
/// sweep, and by `scans --prune`. Once the lock is let go, the next save
/// removes both.
#[test]
fn p5_mcp_05_a_write_whose_lock_file_is_locked_is_kept_whatever_its_pid_and_age() {
    let env = TestEnv::new();
    let root = tree(&env, 40);
    let first = save(&env, &root);
    assert!(first.status.success(), "{first:?}");
    let (file, lock) = write_files(
        &env,
        &format!("aaaaaaaaaaaa.db.tmp-{}", gone_pid()),
        Duration::from_secs(2 * 86_400),
    );
    let held = hold_lock(&lock);
    let saved = save(&env, &root);
    let after_save = file.exists() && lock.exists();
    let pruned = prune(&env);
    let after_prune = file.exists() && lock.exists();
    drop(held);
    let_go(&lock);
    assert!(saved.status.success(), "{saved:?}");
    assert!(
        after_save,
        "the save's sweep removed a locked write's files"
    );
    assert!(after_prune, "--prune removed a locked write's files");
    assert_eq!(pruned, Vec::new());
    let next = save(&env, &root);
    assert!(next.status.success(), "{next:?}");
    assert!(
        !file.exists() && !lock.exists(),
        "a write no lock holds, its writer gone, stays"
    );
}

/// A temporary file with no lock file beside it, as an earlier duscope's
/// writer leaves one, judged by its writer's process id and its age alone:
/// one whose writer's id names no process here goes at the next save; one
/// whose writer's id runs stays while it is a day old or younger, and goes
/// once it is older.
#[test]
fn p5_mcp_05_a_temporary_without_its_lock_file_is_judged_by_its_writer_s_pid_and_age() {
    let env = TestEnv::new();
    let root = tree(&env, 40);
    let first = save(&env, &root);
    assert!(first.status.success(), "{first:?}");
    let scans = env.index_dir().join("scans");
    let gone = scans.join(format!("aaaaaaaaaaaa.db.tmp-{}", gone_pid()));
    let running = scans.join(format!("bbbbbbbbbbbb.db.tmp-{}", std::process::id()));
    std::fs::write(&gone, b"half an index").unwrap();
    std::fs::write(&running, b"half an index").unwrap();
    let saved = save(&env, &root);
    assert!(saved.status.success(), "{saved:?}");
    assert!(!gone.exists(), "a gone writer's file stays");
    assert!(running.exists(), "the save removed a running writer's file");
    age(&running, Duration::from_secs(25 * 3600));
    let next = save(&env, &root);
    assert!(next.status.success(), "{next:?}");
    assert!(
        !running.exists(),
        "a file a day old, no lock holding it, stays"
    );
}

/// A lock file with no temporary file beside it, as a writer killed before
/// it made its temporary file, or after it removed it, leaves one: kept
/// while a process holds its lock, and while its writer's id runs and it
/// is a day old or younger, as a writer about to make its temporary file
/// may not have its lock yet; else the next save removes it.
#[test]
fn p5_mcp_05_a_lock_file_without_its_temporary_goes_once_its_lock_is_free_and_its_writer_gone() {
    let env = TestEnv::new();
    let root = tree(&env, 40);
    let first = save(&env, &root);
    assert!(first.status.success(), "{first:?}");
    let scans = env.index_dir().join("scans");
    let gone = scans.join(format!("cccccccccccc.db.tmp-{}.lock", gone_pid()));
    let running = scans.join(format!("dddddddddddd.db.tmp-{}.lock", std::process::id()));
    std::fs::write(&gone, b"").unwrap();
    std::fs::write(&running, b"").unwrap();
    let held = hold_lock(&gone);
    let saved = save(&env, &root);
    let kept = gone.exists() && running.exists();
    drop(held);
    let_go(&gone);
    assert!(saved.status.success(), "{saved:?}");
    assert!(
        kept,
        "the save removed a held or a running writer's lock file"
    );
    let next = save(&env, &root);
    assert!(next.status.success(), "{next:?}");
    assert!(
        !gone.exists(),
        "a gone writer's lock file, its lock free, stays"
    );
    assert!(
        running.exists(),
        "the save removed a running writer's lock file"
    );
    age(&running, Duration::from_secs(25 * 3600));
    let last = save(&env, &root);
    assert!(last.status.success(), "{last:?}");
    assert!(
        !running.exists(),
        "a lock file a day old, its lock free, stays"
    );
}

/// `scans --prune` of a write whose writer is gone and whose lock file's
/// lock it takes: the temporary file goes first, then the lock file, each a
/// row, so that no temporary file is left without the lock file that keeps
/// it.
#[test]
fn p5_mcp_05_prune_removes_a_gone_writer_s_temporary_file_then_its_lock_file() {
    let env = TestEnv::new();
    let (file, lock) = write_files(
        &env,
        &format!("eeeeeeeeeeee.db.tmp-{}", gone_pid()),
        Duration::ZERO,
    );
    assert_eq!(prune(&env), [removed(&file), removed(&lock)]);
    assert!(!file.exists() && !lock.exists());
}

/// A FIFO, or a link to a file a process holds locked, at a lock file's
/// name never holds a sweep and keeps nothing: a lock file is looked at as
/// a regular file alone, no link followed and no FIFO opened. The temporary
/// file beside each, its writer gone, goes; what is at the lock file's name
/// stays, and so does the file the link leads to.
#[test]
fn p5_mcp_05_a_fifo_or_a_link_at_a_lock_file_s_name_neither_holds_a_sweep_nor_keeps_a_file() {
    use std::os::unix::fs::FileTypeExt;
    let env = TestEnv::new();
    let scans = env.index_dir().join("scans");
    std::fs::create_dir_all(&scans).unwrap();
    let pid = gone_pid();
    let by_fifo = scans.join(format!("111111111111.db.tmp-{pid}"));
    let by_link = scans.join(format!("222222222222.db.tmp-{pid}"));
    std::fs::write(&by_fifo, b"half an index").unwrap();
    std::fs::write(&by_link, b"half an index").unwrap();
    let fifo = scans.join(format!("111111111111.db.tmp-{pid}.lock"));
    let made = env.command("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success(), "mkfifo {}", fifo.display());
    let elsewhere = env.tmp_dir().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let target = elsewhere.join("locked");
    std::fs::write(&target, b"").unwrap();
    let held = hold_lock(&target);
    let link = scans.join(format!("222222222222.db.tmp-{pid}.lock"));
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let pruned = prune(&env);
    drop(held);
    assert_eq!(pruned, [removed(&by_fifo), removed(&by_link)]);
    assert!(
        std::fs::symlink_metadata(&fifo)
            .unwrap()
            .file_type()
            .is_fifo()
    );
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(target.exists());
}

/// A process the test started, killed and reaped should the test end before
/// it does, so that none is left running, or stopped.
struct Started(Option<Child>);

impl Started {
    fn child(&mut self) -> &mut Child {
        self.0.as_mut().unwrap()
    }

    /// Its output, once it has ended.
    fn output(mut self) -> std::process::Output {
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// How long `DUSCOPE_TEST_LOCK_PAUSE_MS` holds a save between making its
/// lock file and locking it: far longer than the test takes to stop it
/// there.
const SAVE_PAUSE_MS: &str = "2000";

/// How long it holds a sweep between its look at a lock file and its
/// removal: longer than the save, stopped in its own pause and let go on as
/// the sweep begins to wait, takes to try for its lock.
const SWEEP_PAUSE_MS: &str = "4000";

/// `scan --save` of `root`, held between making its lock file and locking
/// it, and stopped there (`SIGSTOP`), as a writer the scheduler has not run
/// yet is; and the lock file. Its write is held as well, for
/// [`prune_during_the_write`].
fn stopped_before_its_lock(env: &TestEnv, root: &Path) -> (Started, PathBuf) {
    let mut writer = Started(Some(
        env.cmd()
            .arg("scan")
            .arg(root)
            .args(["--save", "--json"])
            .env("DUSCOPE_TEST_LOCK_PAUSE_MS", SAVE_PAUSE_MS)
            .env("DUSCOPE_TEST_SLOW_WRITE_MS", "2000")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let started = Instant::now();
    let lock = loop {
        if let [lock] = temporaries(env).as_slice()
            && lock.ends_with(".lock")
        {
            break env.index_dir().join("scans").join(lock);
        }
        assert!(
            writer.child().try_wait().unwrap().is_none(),
            "the save ended before it made its lock file"
        );
        assert!(
            started.elapsed() < PATIENCE,
            "no lock file: {:?}",
            scans(env)
        );
        thread::sleep(Duration::from_millis(5));
    };
    signal(writer.child(), "STOP");
    (writer, lock)
}

/// What a sweep that cannot see the writer's process id found of a save
/// under way ([`prune_during_the_write`]).
struct DuringTheWrite {
    /// The save's files once its write had begun.
    files: Vec<String>,
    /// Whether they were one write's, its lock file locked.
    locked: bool,
    /// The lock file's inode then.
    lock_ino: Option<u64>,
    /// What `scans --prune` removed then.
    pruned: Vec<(String, String)>,
}

/// Lets the save `writer` go on until its write has begun, stops it there,
/// and runs `scans --prune` with its files aged two days, as a sweep that
/// cannot see its writer's process id runs: on another system, or in
/// another PID namespace. Then lets it go on to its end.
fn prune_during_the_write(env: &TestEnv, writer: &mut Started) -> DuringTheWrite {
    use std::os::unix::fs::MetadataExt;
    signal(writer.child(), "CONT");
    wait_for_the_write(env, writer.child());
    signal(writer.child(), "STOP");
    let folder = env.index_dir().join("scans");
    let files = temporaries(env);
    let locked = one_write(&files) && locked(&folder.join(&files[1]));
    let lock_ino = files
        .get(1)
        .and_then(|lock| std::fs::metadata(folder.join(lock)).ok())
        .map(|meta| meta.ino());
    for name in &files {
        age(&folder.join(name), Duration::from_secs(2 * 86_400));
    }
    let pruned = prune(env);
    signal(writer.child(), "CONT");
    DuringTheWrite {
        files,
        locked,
        lock_ino,
        pruned,
    }
}

/// A save whose lock file a sweep removed before the save had its lock,
/// the sweep looking at it as one whose writer it cannot see: the save
/// finds it gone once it has the lock, of the removed file, and makes it
/// again, and locks that before it makes its temporary file. A sweep then
/// keeps both.
#[test]
fn p5_mcp_05_a_lock_file_a_sweep_removed_before_its_lock_was_had_is_made_again() {
    let env = TestEnv::new();
    let root = tree(&env, 40);
    let (mut writer, lock) = stopped_before_its_lock(&env, &root);
    age(&lock, Duration::from_secs(2 * 86_400));
    let first = prune(&env);
    assert_eq!(
        first,
        [removed(&lock)],
        "the sweep kept a lock file no lock held"
    );
    let during = prune_during_the_write(&env, &mut writer);
    let out = writer.output();
    assert!(
        during.locked,
        "the save made its temporary file without its lock file locked at its name: {:?}",
        during.files
    );
    assert_eq!(
        during.pruned,
        Vec::new(),
        "the sweep removed a live write's files"
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(temporaries(&env), Vec::<String>::new());
    assert_eq!(scans(&env).len(), 1, "{:?}", scans(&env));
}

/// A sweep holds its look at a lock file, a shared lock, until it has
/// removed that write's files: the save, let go on while the sweep waits
/// between its look and its removal, finds its lock held through every
/// try, removes its lock file and makes another, which it locks; the
/// sweep's removal, of the file it looked at, then leaves the new one, and
/// removes nothing. A sweep then keeps both of the save's files.
#[test]
fn p5_mcp_05_a_sweep_holds_its_look_at_a_lock_file_until_it_has_removed_the_files() {
    use std::os::unix::fs::MetadataExt;
    let env = TestEnv::new();
    let root = tree(&env, 40);
    let (mut writer, lock) = stopped_before_its_lock(&env, &root);
    age(&lock, Duration::from_secs(2 * 86_400));
    let looked_at = std::fs::metadata(&lock).unwrap().ino();
    let mut sweep = Started(Some(
        env.cmd()
            .args(["scans", "--prune", "--json", "--debug"])
            .env("DUSCOPE_TEST_LOCK_PAUSE_MS", SWEEP_PAUSE_MS)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let stderr = sweep.child().stderr.take().unwrap();
    let (lines, read) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let started = Instant::now();
    loop {
        let left = PATIENCE.saturating_sub(started.elapsed());
        match read.recv_timeout(left) {
            Ok(line) if line.contains("DUSCOPE_TEST_LOCK_PAUSE_MS") => break,
            Ok(_) => {}
            Err(e) => panic!("the sweep never waited between its look and its removal: {e}"),
        }
    }
    signal(writer.child(), "CONT");
    let swept = sweep.output();
    assert_eq!(
        pruned_rows(&swept),
        Vec::new(),
        "the sweep removed the lock file of a save that had its lock as the sweep waited"
    );
    let during = prune_during_the_write(&env, &mut writer);
    let out = writer.output();
    assert!(
        during.locked,
        "the save made its temporary file without its lock file locked at its name: {:?}",
        during.files
    );
    assert_ne!(
        during.lock_ino,
        Some(looked_at),
        "the save locked the lock file the sweep looked at"
    );
    assert_eq!(
        during.pruned,
        Vec::new(),
        "the sweep removed a live write's files"
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(temporaries(&env), Vec::<String>::new());
    assert_eq!(scans(&env).len(), 1, "{:?}", scans(&env));
}
