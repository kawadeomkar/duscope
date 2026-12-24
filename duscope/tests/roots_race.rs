//! P5-SEC-07, by hand: two races against the built server, as
//! fast as the system renames, asserting that no reply names or measures
//! the tree outside the roots. Ignored, and in no list `just platform-tests`
//! runs: a race loop proves nothing in CI, the deterministic tests in
//! `duscope/src/verbs/mcp/roots_tests.rs` carry the proof. Run it with
//!
//! ```text
//! cargo test --release -p duscope --test roots_race -- --ignored --nocapture
//! ```
//!
//! and read the tallies it prints on stderr.
//!
//! - The swap: `R/flip` is renamed in turn between a directory inside the
//!   root and a symbolic link to `private-outside/sub`, which a newer saved
//!   scan, hidden by the roots, holds.
//! - The dangling link: `R/dangling` leads to `private-outside/nope`, which
//!   another process makes appear and disappear; a saved scan holds it.
//!
//! The outside tree's names hold `private-outside` and `secret`, and each of
//! its files is 777,777 bytes. A refusal's message that names where a path
//! resolves (a separate matter) is counted apart, not as a leak.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

/// What only the outside tree holds, in a name or a size.
const OUTSIDE: [&str; 3] = ["private-outside", "secret", "777777"];

/// The calls of each loop, at most, and its time.
const CALLS: usize = 3000;
const SECONDS: u64 = 8;

/// The tree, the scans saved of it, and the server's root.
struct Tree {
    base: PathBuf,
    root: PathBuf,
}

/// Writes the files of `dir`: `deeper/diary.txt` and `notes.txt`, each
/// `size` bytes, and when `secret`, files named so.
fn fill(dir: &Path, size: usize, secret: bool) {
    std::fs::create_dir_all(dir.join("deeper")).unwrap();
    std::fs::write(dir.join("deeper/diary.txt"), vec![1u8; size]).unwrap();
    std::fs::write(dir.join("notes.txt"), vec![2u8; size]).unwrap();
    if secret {
        std::fs::write(dir.join("deeper/secret.txt"), vec![3u8; size]).unwrap();
        std::fs::write(dir.join("secret.bin"), vec![4u8; size]).unwrap();
    }
}

/// Saves a scan of `path`; its id.
fn save(env: &TestEnv, path: &Path) -> String {
    let out = env
        .cmd()
        .args(["scan", "--save", "--json"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
    envelope["scan"]["id"].as_str().unwrap().to_owned()
}

impl Tree {
    /// `R` with `flip.d` and `flip.l`, a link to `private-outside/sub`;
    /// `R/dangling`, a link to `private-outside/nope`, which is away as
    /// `nope.away`. Saved: a scan of the directory above `R` (with `flip` a
    /// directory), of `R`, then the newest, of `private-outside` with `nope`
    /// in place, which the roots hide.
    fn new(env: &TestEnv) -> (Tree, String) {
        let base = env.work_dir().canonicalize().unwrap().join("tree");
        let root = base.join("R");
        let outside = base.join("private-outside");
        fill(&root.join("flip"), 3000, false);
        fill(&outside.join("sub"), 777_777, true);
        fill(&outside.join("nope"), 777_777, true);
        symlink(outside.join("sub"), root.join("flip.l")).unwrap();
        symlink(outside.join("nope"), root.join("dangling")).unwrap();
        let above = save(env, &base);
        save(env, &root);
        save(env, &outside);
        std::fs::rename(root.join("flip"), root.join("flip.d")).unwrap();
        std::fs::rename(outside.join("nope"), outside.join("nope.away")).unwrap();
        (Tree { base, root }, above)
    }
}

/// The server, started with `--roots R`, after the handshake.
struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl Server {
    fn start(env: &TestEnv, root: &Path) -> Server {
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
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut server = Server {
            child,
            stdin,
            stdout,
            next: 1,
        };
        server.send(
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "race", "version": "1"}}}),
        );
        server.recv();
        server.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        server
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// Calls `tool` with `arguments` `count` times, 32 in flight at once,
    /// within `deadline`; each reply's result.
    fn calls(&mut self, tool: &str, arguments: &Value, deadline: Instant) -> Vec<Value> {
        let mut results = Vec::new();
        while results.len() < CALLS && Instant::now() < deadline {
            let batch = 32.min(CALLS - results.len());
            for _ in 0..batch {
                let id = self.next;
                self.next += 1;
                self.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": {"name": tool, "arguments": arguments}}));
            }
            for _ in 0..batch {
                results.push(self.recv()["result"].take());
            }
        }
        results
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A loop's tally: each kind of reply and how many came; and the leaks.
#[derive(Default)]
struct Tally {
    kinds: BTreeMap<String, usize>,
    leaks: usize,
    first_leak: Option<Value>,
    calls: usize,
}

impl Tally {
    fn add(&mut self, result: &Value) {
        self.calls += 1;
        let content = &result["structuredContent"];
        let code = content["error"]["code"].as_str();
        let kind = match code {
            Some(code) => format!("error {code}"),
            None if content["ok"] == true => "ok".to_owned(),
            None => "other".to_owned(),
        };
        *self.kinds.entry(kind).or_default() += 1;
        // A refusal's message names where the path resolves: a separate matter.
        if code == Some("refused_path") {
            return;
        }
        let text = result.to_string();
        if OUTSIDE.iter().any(|mark| text.contains(mark)) {
            self.leaks += 1;
            self.first_leak.get_or_insert_with(|| result.clone());
        }
    }

    fn print(&self, what: &str) {
        eprintln!("{what}: {} calls, {} leaks", self.calls, self.leaks);
        for (kind, count) in &self.kinds {
            eprintln!("  {count:6}  {kind}");
        }
        if let Some(leak) = &self.first_leak {
            eprintln!("  first leak: {leak:#}");
        }
    }
}

/// Renames `a` to `b` and back, and the like, as fast as it can until
/// `stop`.
fn flipper(pairs: Vec<(PathBuf, PathBuf)>, stop: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            for (a, b) in &pairs {
                let _ = std::fs::rename(a, b);
            }
        }
    })
}

/// Runs each call in `calls` against a fresh server while `pairs` are
/// renamed in turn; the tallies.
fn race(
    env: &TestEnv,
    tree: &Tree,
    pairs: &[(PathBuf, PathBuf)],
    calls: &[(&str, Value)],
) -> Vec<(String, Tally)> {
    let mut tallies = Vec::new();
    for (tool, arguments) in calls {
        let mut server = Server::start(env, &tree.root);
        let stop = Arc::new(AtomicBool::new(false));
        let flips = flipper(pairs.to_vec(), Arc::clone(&stop));
        let deadline = Instant::now() + Duration::from_secs(SECONDS);
        let results = server.calls(tool, arguments, deadline);
        stop.store(true, Ordering::Relaxed);
        flips.join().unwrap();
        let mut tally = Tally::default();
        for result in &results {
            tally.add(result);
        }
        tallies.push((format!("{tool} {arguments}"), tally));
    }
    tallies
}

#[test]
#[ignore = "a race loop against the built server, run by hand"]
fn p5_sec_07_stress_no_reply_names_or_measures_the_tree_outside_the_roots() {
    let env = TestEnv::new();
    let (tree, above) = Tree::new(&env);
    let flip = tree.root.join("flip");
    let as_dir = tree.root.join("flip.d");
    let as_link = tree.root.join("flip.l");
    let path = |p: &Path| Value::from(p.to_str().unwrap());
    let swap = vec![
        (as_dir.clone(), flip.clone()),
        (flip.clone(), as_dir.clone()),
        (as_link.clone(), flip.clone()),
        (flip.clone(), as_link.clone()),
    ];
    let diary = flip.join("deeper/diary.txt");
    let swaps = race(
        &env,
        &tree,
        &swap,
        &[
            (
                "duscope_top",
                json!({"path": path(&flip), "files": true, "limit": 5}),
            ),
            (
                "duscope_top",
                json!({"path": path(&flip), "files": true, "limit": 5, "scan_id": above}),
            ),
            ("duscope_summary", json!({"path": path(&flip)})),
            ("duscope_explain", json!({"path": path(&diary)})),
            ("duscope_explain", json!({"path": path(&flip)})),
            ("duscope_scan", json!({"root": path(&flip)})),
            // Below the swapped entry.
            ("duscope_scan", json!({"root": path(&flip.join("deeper"))})),
        ],
    );
    // Leave flip as the directory, whichever name it ended under.
    if std::fs::symlink_metadata(&flip).is_ok_and(|m| m.file_type().is_symlink()) {
        std::fs::rename(&flip, &as_link).unwrap();
    }
    if !as_dir.exists() {
        std::fs::rename(&flip, &as_dir).unwrap();
    }
    let outside = tree.base.join("private-outside");
    let dangle = vec![
        (outside.join("nope.away"), outside.join("nope")),
        (outside.join("nope"), outside.join("nope.away")),
    ];
    let dangling = tree.root.join("dangling");
    let dangles = race(
        &env,
        &tree,
        &dangle,
        &[
            ("duscope_summary", json!({"path": path(&dangling)})),
            (
                "duscope_top",
                json!({"path": path(&dangling), "files": true}),
            ),
            (
                "duscope_explain",
                json!({"path": path(&dangling.join("deeper/diary.txt"))}),
            ),
            ("duscope_explain", json!({"path": path(&dangling)})),
        ],
    );
    let mut leaks = 0;
    for (what, tally) in swaps.iter().chain(&dangles) {
        tally.print(what);
        leaks += tally.leaks;
    }
    assert_eq!(leaks, 0, "replies named or measured the outside tree");
}
