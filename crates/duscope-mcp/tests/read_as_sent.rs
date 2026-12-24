//! P5-SEC-14: the `duscope mcp` binary reads each message as its client sent
//! it, over its stdin and stdout. A key that `serde_json`'s own `Value` reader
//! gives a meaning of its own is read as any other key: a call whose
//! arguments hold it is refused by the tool's input schema, as one holding
//! any key the schema does not name, and nothing the client did not send is
//! planned, moved, answered or cancelled.
//!
//! The binary is the one the build put beside this test: `cargo build -p
//! duscope` first, or run the workspace's tests.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

/// The key `serde_json`'s `Value` reader reads, in this build, as the JSON
/// text in its string when it is an object's first key (the premise is
/// checked by `jsonrpc`'s unit tests).
const KEY: &str = "$serde_json::private::RawValue";

/// `duscope mcp --roots ROOT --allow-delete` under `env`, its stderr in a
/// file, after the 2025-11-25 handshake.
struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl Server {
    fn start(env: &TestEnv, root: &Path) -> Server {
        let stderr = env.root().join("server.log");
        let mut child = env
            .cmd()
            .arg("mcp")
            .arg("--roots")
            .arg(root)
            .arg("--allow-delete")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(stderr).unwrap())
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
        server.request(
            "initialize",
            &json!({"protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "read-as-sent", "version": "1"}})
            .to_string(),
        );
        server.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        server
    }

    /// Writes `line`, byte for byte, and a newline.
    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// The next message the server writes.
    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"))
    }

    /// The answer to `method` with `params`, sent as the JSON text given.
    fn request(&mut self, method: &str, params: &str) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#
        ));
        loop {
            let message = self.recv();
            if message["id"] == id {
                return message;
            }
        }
    }

    /// `tool`'s result for `arguments`, which are sent as `serde_json` writes
    /// them: every key as it is.
    fn call(&mut self, tool: &str, arguments: &Value) -> Value {
        let params = json!({"name": tool, "arguments": arguments}).to_string();
        let mut answer = self.request("tools/call", &params);
        assert!(answer.get("error").is_none(), "{answer}");
        answer["result"].take()
    }

    /// Whether `duscope_delete`'s items take a `path` beside their handle.
    fn items_take_a_path(&mut self) -> bool {
        let answer = self.request("tools/list", "{}");
        let tools = answer["result"]["tools"].as_array().unwrap();
        let delete = tools
            .iter()
            .find(|tool| tool["name"] == "duscope_delete")
            .unwrap();
        delete["inputSchema"]["properties"]["items"]["items"]["properties"]
            .get("path")
            .is_some()
    }

    fn stop(self) {
        let Server {
            mut child, stdin, ..
        } = self;
        drop(stdin);
        assert!(child.wait().unwrap().success());
    }

    /// Closes the input, and returns every message the server writes until
    /// it ends, which it does with success.
    fn finish(self) -> Vec<Value> {
        let Server {
            mut child,
            stdin,
            stdout,
            ..
        } = self;
        drop(stdin);
        let messages = stdout
            .lines()
            .map(|line| {
                let line = line.unwrap();
                serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"))
            })
            .collect();
        assert!(child.wait().unwrap().success());
        messages
    }
}

/// A saved scan of `tree/{victim.bin, keep.bin}` under `env`: the tree.
fn tree(env: &TestEnv) -> PathBuf {
    let root = env.work_dir().canonicalize().unwrap().join("tree");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("victim.bin"), vec![1u8; 300_000]).unwrap();
    fs::write(root.join("keep.bin"), vec![2u8; 5_000]).unwrap();
    let out = env
        .cmd()
        .args(["scan", "--save", "--json"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    root
}

/// `duscope_delete`'s item for `path`, from `explain --json`'s handle and
/// `freeable_now_bytes`, with the path where the tool's items take one.
fn item(env: &TestEnv, server: &mut Server, path: &Path) -> Value {
    let out = env
        .cmd()
        .args(["explain", "--json"])
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let explained: Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut item = json!({
        "handle": explained["result"]["handle"],
        "expect_bytes": explained["result"]["freeable_now_bytes"],
    });
    if server.items_take_a_path() {
        item["path"] = json!(path);
    }
    item
}

/// That `result` is the refusal of `argument` by the tool's input schema
/// (`usage`), before anything was planned.
fn refused_by_the_schema(result: &Value, argument: &str) {
    assert_eq!(result["isError"], true, "{result}");
    let error = &result["structuredContent"]["error"];
    assert_eq!(error["code"], "usage", "{result}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.starts_with(&format!("the argument {argument} must be")),
        "{result}"
    );
}

/// That the tree is as `tree` made it, and nothing reached the test's own
/// Trash (Linux's; on macOS the test environment refuses a move on the
/// startup volume).
fn untouched(env: &TestEnv, root: &Path) {
    assert!(root.join("victim.bin").exists(), "victim.bin moved");
    assert!(root.join("keep.bin").exists(), "keep.bin moved");
    let trash = env.xdg_data_home().join("Trash/files");
    assert!(
        !trash.exists() || fs::read_dir(&trash).unwrap().next().is_none(),
        "something reached the Trash"
    );
}

#[test]
fn p5_sec_14_a_delete_item_held_in_the_key_is_refused_before_planning() {
    let env = TestEnv::new();
    let root = tree(&env);
    let mut server = Server::start(&env, &root);
    let item = item(&env, &mut server, &root.join("victim.bin"));
    // The item as sent plainly is planned, as a dry run.
    let plain = server.call("duscope_delete", &json!({"items": [item]}));
    assert_eq!(plain["isError"], false, "{plain}");
    // Held in the key, the item is an object with one member the schema does
    // not name, and nothing is planned.
    let wrapped = json!({"items": [{KEY: item.to_string()}]});
    let result = server.call("duscope_delete", &wrapped);
    refused_by_the_schema(&result, "items");
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("victim.bin"), "{text}");
    server.stop();
    untouched(&env, &root);
}

#[test]
fn p5_sec_14_dry_run_held_in_the_key_is_refused_and_nothing_moves() {
    // Were the key read as the text in its string, the first call below would
    // move victim.bin. On macOS only the test environment's refusal
    // (`DUSCOPE_TEST_TRASH`, honoured in debug builds alone) would then keep
    // it out of the account's own Trash, and the test and the binary it runs
    // share their profile. On Linux such a move goes to the test's own
    // Trash, under its data home beside the tree, in every build.
    if cfg!(target_os = "macos") && !cfg!(debug_assertions) {
        eprintln!(
            "skipped: on macOS a release build would let a regression move victim.bin into the account's own Trash"
        );
        return;
    }
    let env = TestEnv::new();
    let root = tree(&env);
    let mut server = Server::start(&env, &root);
    let item = item(&env, &mut server, &root.join("victim.bin"));
    for dry_run in ["false", "true"] {
        let arguments = json!({"items": [item], "dry_run": {KEY: dry_run}});
        let result = server.call("duscope_delete", &arguments);
        refused_by_the_schema(&result, "dry_run");
        untouched(&env, &root);
    }
    // The item and the dry run held in the key together are refused too.
    let arguments = json!({"items": [{KEY: item.to_string()}], "dry_run": {KEY: "false"}});
    let result = server.call("duscope_delete", &arguments);
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(
        result["structuredContent"]["error"]["code"], "usage",
        "{result}"
    );
    server.stop();
    untouched(&env, &root);
}

#[test]
fn p5_sec_14_a_path_held_in_the_key_is_refused() {
    let env = TestEnv::new();
    let root = tree(&env);
    let mut server = Server::start(&env, &root);
    let victim = root.join("victim.bin");
    let quoted = json!(victim).to_string();
    for tool in ["duscope_explain", "duscope_summary"] {
        let result = server.call(tool, &json!({"path": {KEY: quoted}}));
        refused_by_the_schema(&result, "path");
        // The whole arguments held in the key are one argument the tool
        // does not take.
        let arguments = json!({"path": victim}).to_string();
        let result = server.call(tool, &json!({KEY: arguments}));
        assert_eq!(result["isError"], true, "{result}");
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["code"], "usage", "{result}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .starts_with(&format!("unknown argument {KEY}")),
            "{result}"
        );
    }
    server.stop();
}

#[test]
fn p5_sec_14_a_cancellation_held_in_the_key_cancels_nothing() {
    let env = TestEnv::new();
    let root = tree(&env);
    // Enough entries that the scan below still runs while the server reads
    // the lines after it.
    for dir in 0..40 {
        let dir = root.join(format!("d{dir}"));
        fs::create_dir_all(&dir).unwrap();
        for file in 0..50 {
            fs::write(dir.join(format!("f{file}")), b"x").unwrap();
        }
    }
    let mut server = Server::start(&env, &root);
    let call = |id: u64, name: &str, arguments: &Value| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}})
    };
    let cancel = |params: &Value| json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": params});
    // 11 runs while 12 and 13 wait behind it. The cancellation of 12 held in
    // the key, whole or as its requestId, names no request, and 12 runs; the
    // cancellation of 13, sent plainly, is taken, and 13 never runs.
    let lines = [
        call(11, "duscope_scan", &json!({"root": root})),
        call(12, "duscope_scans", &json!({})),
        cancel(&json!({KEY: r#"{"requestId":12}"#})),
        cancel(&json!({"requestId": {KEY: "12"}})),
        call(13, "duscope_scans", &json!({})),
        cancel(&json!({"requestId": 13})),
    ];
    for line in &lines {
        server.send(&line.to_string());
    }
    let answers = server.finish();
    let mut ids: Vec<u64> = answers
        .iter()
        .map(|answer| answer["id"].as_u64().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, [11, 12], "{answers:#?}");
    for answer in &answers {
        assert_eq!(answer["result"]["isError"], false, "{answer}");
    }
}

#[test]
fn p5_sec_14_params_or_a_message_held_in_the_key_are_refused() {
    let env = TestEnv::new();
    let root = tree(&env);
    let mut server = Server::start(&env, &root);
    // Held in the key: tools/call's params, which then name no tool; a
    // tool's name, and initialize's protocolVersion, which are then no
    // strings.
    let params = json!({"name": "duscope_summary", "arguments": {"path": root}}).to_string();
    let rows = [
        ("tools/call", json!({KEY: params}), "tools/call's name"),
        (
            "tools/call",
            json!({"name": {KEY: r#""duscope_summary""#}, "arguments": {"path": root}}),
            "tools/call's name",
        ),
        (
            "initialize",
            json!({"protocolVersion": {KEY: r#""2025-11-25""#}, "capabilities": {},
                "clientInfo": {"name": "read-as-sent", "version": "1"}}),
            "protocolVersion",
        ),
    ];
    for (method, params, what) in rows {
        let answer = server.request(method, &params.to_string());
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
        let message = format!("invalid params: {what} must be a string");
        assert_eq!(answer["error"]["message"], message.as_str(), "{answer}");
        assert!(answer.get("result").is_none(), "{answer}");
    }
    // A whole message held in the key: not a request, answered without an
    // id, and the server reads on.
    let message = json!({"jsonrpc": "2.0", "id": 99, "method": "tools/list"}).to_string();
    server.send(&json!({KEY: message}).to_string());
    let answer = server.recv();
    assert_eq!(answer["error"]["code"], -32600, "{answer}");
    assert!(answer.get("id").is_none(), "{answer}");
    let answer = server.request("tools/list", "{}");
    assert!(answer["result"]["tools"].is_array(), "{answer}");
    server.stop();
}
