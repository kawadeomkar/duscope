//! P3-MCP-03: `duscope mcp` through the binary: the flags it starts with,
//! `tools/list` against its golden, every tool's `structuredContent` against
//! `duscope <verb> --json` on the fixture tree, and the roots' refusals
//! through a tool.
//!
//! The server is started with `DUSCOPE_TEST_MCP_TOOLS`, which a debug build
//! answers with two fixture tools (`test_summary`, `test_top`) beside the
//! shipped ones; they go through the same registry, roots and runner, and
//! test the machinery whatever the shipped tools become.
//!
//! P3-MCP-04: the scan group's tools against their verbs, argument by
//! argument, and the two verb flags they rest on: `scan --reuse` and
//! `scans PATH...`.
//!
//! P3-MCP-07: the analysis group's tools against their verbs; the scan
//! `duscope_query` and `duscope_schema` read, which must lie inside the
//! roots; hostile statements refused through the tool as through the verb;
//! and `duscope_diff` compared under the roots.
//!
//! P3-MCP-05: the calls one at a time on the worker: two scans of one root
//! in turn, a scan's progress (`DUSCOPE_TEST_MCP_PROGRESS_MS` shortens its
//! two seconds), the deadline (`DUSCOPE_TEST_MCP_DEADLINE_MS`), a cancelled
//! call, and the scans a client that died had queued.
//!
//! P3-MCP-09: a failed save through `duscope_scan`, and the index directory
//! and the configuration file the server reads.
//!
//! P3-MCP-02: the `instructions` the server gives, the agent briefing up to
//! its last whole line within 4,096 characters.
//!
//! P3-MCP-08: a verb that panics (`DUSCOPE_TEST_MCP_TOOLS=panic` adds the
//! fixture tool `test_panic`), under `DUSCOPE_TEST_PANIC=abort`, which ends
//! the process after the panic hook as the release build's abort does;
//! under `=sigabrt`, which really aborts there, on Linux alone; and without
//! it, where the server survives.
//!
//! P5-CORE-14: `duscope_query`'s refusals of many statements and of one that
//! looks at no clock, each with the server alive after it, and its hint past
//! the call's deadline.
//!
//! P5-MCP-02: every reply within the `maxResultSizeChars` the tools declare,
//! long answers, long errors and long objects alike, and a failed delete
//! with its error, never spilled; and what a server's
//! calls leave in the index directory, bounded by the server, beside the
//! scans and spills a person made, which stay.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use duscope_core::query::timegrammar;
use duscope_testkit::{TestEnv, golden};
use serde_json::{Value, json};

/// The tools a release build offers.
const SHIPPED: [&str; 11] = [
    "duscope_by_type",
    "duscope_caches",
    "duscope_diff",
    "duscope_explain",
    "duscope_query",
    "duscope_scan",
    "duscope_scans",
    "duscope_schema",
    "duscope_stale",
    "duscope_summary",
    "duscope_top",
];

/// P3-MCP-04's tools.
const SCAN_GROUP: [&str; 6] = [
    "duscope_scan",
    "duscope_scans",
    "duscope_summary",
    "duscope_top",
    "duscope_by_type",
    "duscope_stale",
];

/// P3-MCP-07's tools.
const ANALYSIS_GROUP: [&str; 5] = [
    "duscope_caches",
    "duscope_explain",
    "duscope_query",
    "duscope_schema",
    "duscope_diff",
];

/// The fixture tools a debug build adds under `DUSCOPE_TEST_MCP_TOOLS`.
const FIXTURE_TOOLS: [&str; 2] = ["test_summary", "test_top"];

/// What a server wrote.
struct Served {
    lines: Vec<String>,
    stderr: String,
    output: Output,
}

impl Served {
    /// The result of the response to request `id`.
    fn result(&self, id: u64) -> Value {
        let response = self.response(id);
        response
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("request {id} got no result: {response}"))
    }

    fn response(&self, id: u64) -> Value {
        self.lines
            .iter()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|message| message["id"] == id)
            .unwrap_or_else(|| panic!("no response to {id}: {:#?}", self.lines))
    }

    /// The raw line of the response to `id`.
    fn line(&self, id: u64) -> &str {
        self.lines
            .iter()
            .find(|line| serde_json::from_str::<Value>(line).unwrap()["id"] == id)
            .unwrap()
    }
}

/// `structuredContent` as the response's line holds it, byte for byte.
fn structured_content(line: &str) -> &str {
    let key = r#""structuredContent":"#;
    let start = line.find(key).unwrap_or_else(|| panic!("{line}")) + key.len();
    let mut depth = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in line[start..].char_indices() {
        match (in_string, escaped, c) {
            (true, true, _) => escaped = false,
            (true, false, '\\') => escaped = true,
            (true, false, '"') => in_string = false,
            (false, _, '"') => in_string = true,
            (false, _, '{' | '[') => depth += 1,
            (false, _, '}' | ']') => {
                depth -= 1;
                if depth == 0 {
                    return &line[start..=start + i];
                }
            }
            _ => {}
        }
    }
    panic!("structuredContent does not end: {line}")
}

/// Starts `duscope mcp ARGS` with the fixture tools, sends `requests`,
/// closes stdin, and collects what it wrote.
fn serve(env: &TestEnv, args: &[OsString], requests: &[Value]) -> Served {
    let mut child = env
        .cmd()
        .arg("mcp")
        .args(args)
        .env("DUSCOPE_TEST_MCP_TOOLS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for request in requests {
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    Served {
        lines: String::from_utf8(output.stdout.clone())
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        output,
    }
}

fn roots(paths: &[&Path]) -> Vec<OsString> {
    paths
        .iter()
        .flat_map(|path| [OsString::from("--roots"), path.as_os_str().to_owned()])
        .collect()
}

/// A 2026-07-28 request.
fn request(id: u64, method: &str, extra: &Value) -> Value {
    let mut params = json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        },
    });
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn call(id: u64, tool: &str, arguments: &Value) -> Value {
    request(
        id,
        "tools/call",
        &json!({"name": tool, "arguments": arguments}),
    )
}

/// `duscope ARGS --json`: its stdout without the newline.
fn cli_json(env: &TestEnv, args: &[OsString]) -> String {
    let out = env.cmd().args(args).arg("--json").output().unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .to_owned()
}

/// Saves a scan of `path`: its id.
fn save(env: &TestEnv, path: &Path) -> String {
    let out = env
        .cmd()
        .arg("scan")
        .arg(path)
        .args(["--save", "--json"])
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

/// The fixture tree's `home`, canonical, scanned and saved: it and the id.
fn saved_home(env: &TestEnv) -> (PathBuf, String) {
    let home = env.fixtures().path("home").canonicalize().unwrap();
    let id = save(env, &home);
    (home, id)
}

/// A small tree of its own: `root/{a/file, link -> ../outside}` and
/// `outside/secret`, canonical.
fn small_tree(env: &TestEnv) -> PathBuf {
    let base = env.work_dir().canonicalize().unwrap();
    std::fs::create_dir_all(base.join("root/a")).unwrap();
    std::fs::write(base.join("root/a/file"), vec![0u8; 50_000]).unwrap();
    std::fs::write(base.join("root/top-file"), vec![0u8; 9_000]).unwrap();
    std::fs::create_dir_all(base.join("outside")).unwrap();
    std::fs::write(base.join("outside/secret"), b"x").unwrap();
    symlink(base.join("outside"), base.join("root/link")).unwrap();
    base
}

#[test]
fn p3_mcp_03_mcp_refuses_to_start_without_roots() {
    let env = TestEnv::new();
    let served = serve(&env, &[], &[]);
    assert_eq!(served.output.status.code(), Some(2), "{}", served.stderr);
    assert!(served.lines.is_empty(), "{:?}", served.lines);
    assert!(served.stderr.contains("--roots"), "{}", served.stderr);
}

#[test]
fn p3_mcp_03_a_root_that_is_not_a_directory_is_refused() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    for root in [base.join("nowhere"), base.join("root/a/file")] {
        let served = serve(
            &env,
            &roots(&[&root]),
            &[request(1, "tools/list", &json!({}))],
        );
        assert_eq!(served.output.status.code(), Some(2), "{}", served.stderr);
        assert!(served.lines.is_empty(), "{:?}", served.lines);
        assert!(
            served.stderr.contains(&root.display().to_string()),
            "{}",
            served.stderr
        );
    }
}

#[test]
fn p3_mcp_03_tools_list_matches_its_golden() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let served = serve(
        &env,
        &roots(&[&base.join("root")]),
        &[request(1, "tools/list", &json!({}))],
    );
    let line = served.line(1);
    let normalized = line.replace(
        &format!(r#""version":"{}""#, env!("CARGO_PKG_VERSION")),
        r#""version":"<version>""#,
    );
    golden("mcp_tools_list.snap", &format!("{normalized}\n"));
    let listed = served.result(1);
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    let mut expected: Vec<&str> = SHIPPED.iter().chain(&FIXTURE_TOOLS).copied().collect();
    expected.sort_unstable();
    assert_eq!(names, expected);
    // Every tool declares the size past which it spills: --max-chars.
    let capped = serve(
        &env,
        &[
            roots(&[&base.join("root")]),
            vec!["--max-chars".into(), "5000".into()],
        ]
        .concat(),
        &[request(1, "tools/list", &json!({}))],
    );
    for tool in capped.result(1)["tools"].as_array().unwrap() {
        assert_eq!(
            tool["_meta"]["anthropic/maxResultSizeChars"], 5000,
            "{tool}"
        );
    }
}

#[test]
fn p3_mcp_03_structured_content_is_the_verbs_json_for_every_tool() {
    let env = TestEnv::new();
    let (home, id) = saved_home(&env);
    let library = home.join("Library");
    let path = |p: &Path| p.display().to_string();
    // Each case: the tool, its arguments, and the command line that prints
    // the same envelope. Every tool tools/list lists needs one.
    let cases: Vec<(&str, Value, Vec<OsString>)> = vec![
        (
            "test_summary",
            json!({"path": path(&home)}),
            vec!["summary".into(), "--no-scan".into(), home.clone().into()],
        ),
        (
            "test_summary",
            json!({"scan_id": &id[..6]}),
            vec![
                "summary".into(),
                "--no-scan".into(),
                "--scan".into(),
                id.clone().into(),
                home.clone().into(),
            ],
        ),
        (
            "test_top",
            json!({"path": path(&library), "limit": 3}),
            vec![
                "top".into(),
                "--no-scan".into(),
                "--limit".into(),
                "3".into(),
                library.clone().into(),
            ],
        ),
    ]
    .into_iter()
    .chain(scan_group_cases(&env, &home, &id))
    .chain(analysis_group_cases(&env, &home, &id))
    .collect();
    let requests: Vec<Value> = std::iter::once(request(0, "tools/list", &json!({})))
        .chain(
            cases
                .iter()
                .enumerate()
                .map(|(i, (tool, arguments, _))| call(i as u64 + 1, tool, arguments)),
        )
        .collect();
    let served = serve(&env, &roots(&[&home]), &requests);
    for tool in served.result(0)["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        assert!(
            cases.iter().any(|(case, _, _)| *case == name),
            "{name} has no case comparing it with its verb"
        );
    }
    for (i, (tool, arguments, args)) in cases.iter().enumerate() {
        let id = i as u64 + 1;
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{tool} {arguments}: {result}");
        assert_eq!(
            structured_content(served.line(id)),
            cli_json(&env, args),
            "{tool} {arguments}"
        );
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains('\n'), "{text}");
    }
    // The verbs' footers stay out of the server's log.
    assert!(!served.stderr.contains(" allocated"), "{}", served.stderr);
}

#[test]
fn p3_mcp_03_a_verbs_failure_is_an_error_result_with_its_envelope() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    // Nothing is saved: the verb fails scan_not_found.
    let served = serve(
        &env,
        &roots(&[&root]),
        &[call(1, "test_top", &json!({"path": root}))],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(
        structured_content(served.line(1)),
        cli_json(
            &env,
            &["top".into(), "--no-scan".into(), root.clone().into()]
        )
    );
    let text = result["content"][0]["text"].as_str().unwrap();
    let error = &result["structuredContent"]["error"];
    assert_eq!(error["code"], "scan_not_found");
    assert!(
        text.starts_with(error["message"].as_str().unwrap()),
        "{text}"
    );
    assert!(text.ends_with(error["hint"].as_str().unwrap()), "{text}");
}

#[test]
fn p3_mcp_03_the_roots_refuse_through_a_tool() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let outside = save(&env, &base.join("outside"));
    save(&env, &root);
    let cases = [
        (
            json!({"path": root.join("a/../../outside")}),
            "refused_path",
        ),
        (json!({"path": root.join("link/secret")}), "refused_path"),
        (json!({"path": base.join("outside")}), "refused_path"),
        (json!({"path": "a/file"}), "refused_path"),
        (
            json!({"scan_id": env.index_dir().join(format!("scans/{outside}.db"))}),
            "refused_path",
        ),
        (json!({"scan_id": &outside[..8]}), "scan_not_found"),
        (json!({"scan_id": "0000"}), "scan_not_found"),
        (json!({"path": root, "extra": 1}), "usage"),
    ];
    let requests: Vec<Value> = cases
        .iter()
        .enumerate()
        .map(|(i, (arguments, _))| call(i as u64 + 1, "test_summary", arguments))
        .collect();
    let served = serve(&env, &roots(&[&root]), &requests);
    for (i, (arguments, code)) in cases.iter().enumerate() {
        let result = served.result(i as u64 + 1);
        assert_eq!(result["isError"], true, "{arguments}: {result}");
        assert_eq!(
            result["structuredContent"]["error"]["code"], *code,
            "{arguments}: {result}"
        );
        assert_eq!(result["structuredContent"]["ok"], false);
    }
}

#[test]
fn p3_mcp_03_a_scan_above_a_root_is_read_at_the_root() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let id = save(&env, &base.join("root"));
    let a = base.join("root/a");
    let served = serve(
        &env,
        &roots(&[&a]),
        &[
            call(1, "test_summary", &json!({"scan_id": id})),
            call(2, "test_summary", &json!({"scan_id": id, "path": "a/file"})),
            call(
                3,
                "test_summary",
                &json!({"scan_id": id, "path": "top-file"}),
            ),
        ],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        result["structuredContent"]["result"]["path"],
        a.display().to_string()
    );
    assert_eq!(
        structured_content(served.line(1)),
        cli_json(
            &env,
            &[
                "summary".into(),
                "--no-scan".into(),
                "--scan".into(),
                id.clone().into(),
                a.clone().into()
            ]
        )
    );
    // A relative path is read from the scan's root, and must still lie
    // under a root.
    assert_eq!(served.result(2)["isError"], false);
    assert_eq!(
        served.result(3)["structuredContent"]["error"]["code"],
        "refused_path"
    );
}

#[test]
fn p3_mcp_03_stdout_holds_protocol_messages_alone() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let served = serve(
        &env,
        &[roots(&[&home]), vec!["--log-level".into(), "debug".into()]].concat(),
        &[
            request(1, "server/discover", &json!({})),
            request(2, "tools/list", &json!({})),
            call(3, "test_top", &json!({"path": home})),
            call(4, "test_top", &json!({"path": "/"})),
            call(5, "nope", &json!({})),
        ],
    );
    assert!(served.output.status.success(), "{}", served.stderr);
    assert_eq!(served.lines.len(), 5);
    for line in &served.lines {
        let message: Value = serde_json::from_str(line).unwrap();
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
        assert!(message.get("id").is_some(), "{line}");
    }
    assert_eq!(served.response(5)["error"]["code"], -32602);
    // The debug log went to stderr.
    assert!(served.stderr.contains("tools/call"), "{}", served.stderr);
}

#[test]
fn p3_mcp_02_the_instructions_are_the_briefing_up_to_a_whole_line() {
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap();
    let served = serve(
        &env,
        &roots(&[&root]),
        &[request(1, "server/discover", &json!({}))],
    );
    let instructions = served.result(1)["instructions"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent = env.cmd().arg("agent").output().unwrap();
    assert!(agent.status.success(), "{agent:?}");
    let briefing = String::from_utf8(agent.stdout).unwrap();
    // Characters as a JavaScript client counts them: UTF-16 code units.
    let units = |text: &str| text.encode_utf16().count();
    assert!(briefing.starts_with(&instructions));
    assert!(units(&instructions) <= 4096, "{}", units(&instructions));
    assert!(
        instructions.ends_with('\n'),
        "the instructions end inside a line: {:?}",
        instructions.lines().last()
    );
    // The briefing's next line would not fit whole.
    let next = briefing[instructions.len()..]
        .split_inclusive('\n')
        .next()
        .expect("the briefing is longer than the instructions");
    assert!(units(&instructions) + units(next) > 4096, "{next:?} fits");
}

#[test]
fn p5_sec_01_a_linked_scans_is_refused_through_the_tools() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    // The index directory's `scans` a link to a folder elsewhere.
    let elsewhere = base.join("elsewhere-scans");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::create_dir_all(env.index_dir()).unwrap();
    symlink(&elsewhere, env.index_dir().join("scans")).unwrap();
    // A scan saved after its output, the listing, a scan read by path and
    // one named by id: each refused as the command line refuses it, for the
    // user to put right, and no scan id handed out that names no file.
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_scan", &json!({"root": root})),
            call(2, "duscope_scans", &json!({})),
            call(3, "duscope_top", &json!({"path": root})),
            call(
                4,
                "duscope_query",
                &json!({"scan_id": "0123", "sql": "SELECT 1"}),
            ),
        ],
    );
    for id in 1..=4 {
        let result = served.result(id);
        assert_eq!(result["isError"], true, "{result}");
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["code"], "untrusted_index", "{result}");
        assert_eq!(error["retryable"], false, "{result}");
        assert_eq!(error["fixable_by"], "user", "{result}");
        assert!(
            result["structuredContent"].get("scan").is_none(),
            "{result}"
        );
    }
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn p3_mcp_03_a_2025_11_25_client_lists_and_calls_the_tools() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let served = serve(
        &env,
        &roots(&[&home]),
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "t", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "test_summary", "arguments": {"path": home}}}),
        ],
    );
    assert_eq!(
        served.result(1)["capabilities"]["tools"],
        json!({"listChanged": false})
    );
    assert!(served.result(2)["tools"].is_array());
    let called = served.result(3);
    assert_eq!(called["isError"], false, "{called}");
    assert!(called.get("resultType").is_none());
}

#[test]
fn p3_mcp_03_an_envelope_past_max_chars_comes_back_spilled() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let served = serve(
        &env,
        &[roots(&[&home]), vec!["--max-chars".into(), "300".into()]].concat(),
        &[call(1, "test_top", &json!({"path": home, "limit": 50}))],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    let spilled = &result["structuredContent"]["spilled"];
    let file = spilled["path"].as_str().unwrap();
    assert!(
        Path::new(file).starts_with(env.index_dir().join("out")),
        "{file}"
    );
    let whole: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(whole["returned_count"], spilled["rows"]);
}

// P3-MCP-04: the scan group.

/// A tool, its arguments, and the command line that prints the same
/// envelope.
type Case = (&'static str, Value, Vec<OsString>);

/// The command line `words`, split at spaces, then `path`.
fn line(words: &str, path: &Path) -> Vec<OsString> {
    words
        .split_whitespace()
        .map(OsString::from)
        .chain([path.as_os_str().to_owned()])
        .collect()
}

/// The ids of the scans saved under the test's index directory, sorted.
fn saved_ids(env: &TestEnv) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(env.index_dir().join("scans")) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(|entry| {
            let name = entry.unwrap().file_name();
            name.to_str()?.strip_suffix(".db").map(str::to_owned)
        })
        .collect();
    ids.sort();
    ids
}

/// Saves a scan of `path` taken with `flags`: its id.
fn save_with(env: &TestEnv, path: &Path, flags: &[&str]) -> String {
    let out = env
        .cmd()
        .arg("scan")
        .args(flags)
        .arg(path)
        .args(["--save", "--json"])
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

/// `ids`, sorted.
fn sorted<S: AsRef<str>>(ids: &[S]) -> Vec<String> {
    let mut ids: Vec<String> = ids.iter().map(|id| id.as_ref().to_owned()).collect();
    ids.sort();
    ids
}

/// The ids of a listing's rows, sorted.
fn listed_ids(envelope: &Value) -> Vec<String> {
    let ids: Vec<&str> = envelope["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("{envelope}"))
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    sorted(&ids)
}

/// The scan group on the fixture tree's `home`, saved as `id`, the server's
/// one root: each tool without arguments and with every argument it takes,
/// beside the command line that prints the same envelope.
fn scan_group_cases(env: &TestEnv, home: &Path, id: &str) -> Vec<Case> {
    let library = home.join("Library");
    let first_page = cli_json(env, &line("top --no-scan --limit=2", home));
    let first_page: Value = serde_json::from_str(&first_page).unwrap();
    let cursor = first_page["next_cursor"]
        .as_str()
        .unwrap_or_else(|| panic!("{first_page}"));
    vec![
        // A scan younger than max_age is returned, so the envelope is the
        // saved one either way.
        (
            "duscope_scan",
            json!({"max_age": "1h"}),
            line("scan --save --reuse=1h", home),
        ),
        (
            "duscope_scan",
            json!({"root": home, "attrs": "basic", "clones": true, "one_file_system": false,
                "max_age": "1h"}),
            line("scan --save --attrs=basic --clones --reuse=1h", home),
        ),
        ("duscope_scans", json!({}), line("scans", home)),
        (
            "duscope_summary",
            json!({}),
            line("summary --no-scan", home),
        ),
        (
            "duscope_summary",
            json!({"scan_id": &id[..6], "path": "Library"}),
            line(&format!("summary --no-scan --scan {id}"), &library),
        ),
        ("duscope_top", json!({}), line("top --no-scan", home)),
        (
            "duscope_top",
            json!({"scan_id": id, "path": "Library", "files": true, "depth": 3,
                "min_size": "1K", "older_than": "30d", "glob": ["*"],
                "exclude": ["*.log", "*.tmp"], "size": "apparent",
                "fields": ["path", "apparent_bytes"], "limit": 3}),
            line(
                &format!(
                    "top --no-scan --scan {id} --files --depth=3 --min-size=1K \
                     --older-than=30d --glob=* --exclude=*.log --exclude=*.tmp \
                     --size=apparent --fields=path,apparent_bytes --limit=3"
                ),
                &library,
            ),
        ),
        (
            "duscope_top",
            json!({"limit": 2, "cursor": cursor}),
            line(&format!("top --no-scan --limit=2 --cursor={cursor}"), home),
        ),
        (
            "duscope_by_type",
            json!({}),
            line("by-type --no-scan", home),
        ),
        (
            "duscope_by_type",
            json!({"scan_id": id, "path": "Library", "examples": 1, "glob": ["*"],
                "exclude": ["*.log"], "size": "apparent", "fields": ["class", "allocated_bytes"],
                "limit": 2}),
            line(
                &format!(
                    "by-type --no-scan --scan {id} --examples=1 --glob=* --exclude=*.log \
                     --size=apparent --fields=class,allocated_bytes --limit=2"
                ),
                &library,
            ),
        ),
        ("duscope_stale", json!({}), line("stale --no-scan", home)),
        (
            "duscope_stale",
            json!({"scan_id": id, "path": "Library", "older_than": "1d", "min_size": "1",
                "glob": ["*"], "exclude": ["*.log"], "size": "apparent",
                "fields": ["path", "mtime"], "limit": 2}),
            line(
                &format!(
                    "stale --no-scan --scan {id} --older-than=1d --min-size=1 --glob=* \
                     --exclude=*.log --size=apparent --fields=path,mtime --limit=2"
                ),
                &library,
            ),
        ),
    ]
}

#[test]
fn p3_mcp_04_each_tool_answers_with_its_verbs_json() {
    let env = TestEnv::new();
    let (home, id) = saved_home(&env);
    let cases = scan_group_cases(&env, &home, &id);
    for tool in SCAN_GROUP {
        assert!(
            cases.iter().any(|(case, _, _)| *case == tool),
            "{tool} has no case comparing it with its verb"
        );
    }
    let requests: Vec<Value> = cases
        .iter()
        .enumerate()
        .map(|(i, (tool, arguments, _))| call(i as u64 + 1, tool, arguments))
        .collect();
    let served = serve(&env, &roots(&[&home]), &requests);
    for (i, (tool, arguments, args)) in cases.iter().enumerate() {
        let id = i as u64 + 1;
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{tool} {arguments}: {result}");
        assert_eq!(
            structured_content(served.line(id)),
            cli_json(&env, args),
            "{tool} {arguments}"
        );
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            !text.contains("null") && !text.contains('?'),
            "{tool}: {text}"
        );
    }
    // max_age found the saved scan: nothing new was saved.
    assert_eq!(saved_ids(&env), vec![id]);
}

#[test]
fn p3_mcp_04_duscope_scan_saves_a_scan_unless_max_age_finds_one() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let other = json!({"attrs": "full", "clones": false, "one_file_system": true});
    let mut reused_other = other.clone();
    reused_other["max_age"] = json!("1h");
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_scan", &json!({})),
            call(2, "duscope_scan", &other),
            call(3, "duscope_scan", &json!({"max_age": "1h"})),
            call(4, "duscope_scan", &reused_other),
            call(
                5,
                "duscope_scan",
                &json!({"root": root.join("a"), "max_age": "1h"}),
            ),
        ],
    );
    let scan = |id: u64| {
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{result}");
        result["structuredContent"]["scan"].clone()
    };
    let (first, second) = (scan(1), scan(2));
    assert_eq!(first["root"], root.display().to_string());
    assert_eq!(second["attrs"], "full");
    assert_eq!(second["device_confined"], true);
    // max_age returns the scan taken with the same options, of that root.
    assert_eq!(scan(3)["id"], first["id"]);
    assert_eq!(scan(4)["id"], second["id"]);
    let third = scan(5);
    assert_eq!(third["root"], root.join("a").display().to_string());
    let ids: Vec<&str> = [&first, &second, &third]
        .iter()
        .map(|scan| scan["id"].as_str().unwrap())
        .collect();
    assert_eq!(saved_ids(&env), sorted(&ids));
    let text = served.result(1)["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(text.contains(ids[0]), "{text}");
}

#[test]
fn p3_mcp_04_duscope_scan_scans_only_inside_the_roots() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let cases = [
        (json!({"root": base}), "refused_path"),
        (json!({"root": "a"}), "refused_path"),
        (json!({"root": root.join("link")}), "refused_path"),
        (
            json!({"root": root.join("a/../../outside")}),
            "refused_path",
        ),
        (json!({"attrs": "all"}), "usage"),
        (json!({"max_age": 60}), "usage"),
    ];
    let requests: Vec<Value> = cases
        .iter()
        .enumerate()
        .map(|(i, (arguments, _))| call(i as u64 + 1, "duscope_scan", arguments))
        .collect();
    let served = serve(&env, &roots(&[&root]), &requests);
    for (i, (arguments, code)) in cases.iter().enumerate() {
        let result = served.result(i as u64 + 1);
        assert_eq!(result["isError"], true, "{arguments}: {result}");
        assert_eq!(
            result["structuredContent"]["error"]["code"], *code,
            "{arguments}: {result}"
        );
    }
    // With several roots, the call names one.
    let served = serve(
        &env,
        &roots(&[&root, &base.join("outside")]),
        &[call(1, "duscope_scan", &json!({}))],
    );
    let result = served.result(1);
    assert_eq!(result["structuredContent"]["error"]["code"], "usage");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("root"),
        "{result}"
    );
    assert!(saved_ids(&env).is_empty());
}

#[test]
fn p3_mcp_04_duscope_scans_lists_the_scans_under_the_roots_alone() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let (at, under) = (save(&env, &root), save(&env, &root.join("a")));
    let (above, outside) = (save(&env, &base), save(&env, &base.join("outside")));
    let served = serve(
        &env,
        &roots(&[&root]),
        &[call(1, "duscope_scans", &json!({}))],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        listed_ids(&result["structuredContent"]),
        sorted(&[&at, &under])
    );
    // Each root's scans, with several; a scan above a root is not listed.
    let served = serve(
        &env,
        &roots(&[&root.join("a"), &base.join("outside")]),
        &[call(1, "duscope_scans", &json!({}))],
    );
    assert_eq!(
        listed_ids(&served.result(1)["structuredContent"]),
        sorted(&[&under, &outside])
    );
    assert!(!listed_ids(&served.result(1)["structuredContent"]).contains(&above));
}

#[test]
fn p3_mcp_04_the_read_tools_never_scan_or_save() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let tools = [
        "duscope_summary",
        "duscope_top",
        "duscope_by_type",
        "duscope_stale",
    ];
    let requests: Vec<Value> = tools
        .iter()
        .enumerate()
        .map(|(i, tool)| call(i as u64 + 1, tool, &json!({})))
        .chain([call(9, "duscope_scans", &json!({}))])
        .collect();
    let served = serve(&env, &roots(&[&root]), &requests);
    for (i, tool) in tools.iter().enumerate() {
        let result = served.result(i as u64 + 1);
        assert_eq!(result["isError"], true, "{tool}: {result}");
        assert_eq!(
            result["structuredContent"]["error"]["code"], "scan_not_found",
            "{tool}: {result}"
        );
    }
    let listing = served.result(9);
    assert_eq!(listing["structuredContent"]["total_count"], 0, "{listing}");
    assert!(saved_ids(&env).is_empty());
}

#[test]
fn p3_mcp_04_stale_with_atime_reads_a_scan_with_access_times() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let full = save_with(&env, &root, &["--attrs", "full"]);
    save(&env, &root);
    let served = serve(
        &env,
        &roots(&[&root]),
        &[call(
            1,
            "duscope_stale",
            &json!({"atime": true, "older_than": "1h", "min_size": "1"}),
        )],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["scan"]["id"], full.as_str());
    assert_eq!(
        structured_content(served.line(1)),
        cli_json(
            &env,
            &line(
                "stale --no-scan --older-than=1h --min-size=1 --atime --attrs=full",
                &root
            )
        )
    );
}

#[test]
fn p3_mcp_04_a_value_starting_with_a_dash_is_never_read_as_a_flag() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let served = serve(
        &env,
        &roots(&[&home]),
        &[
            call(
                1,
                "duscope_top",
                &json!({"glob": ["-x"], "exclude": ["--files"]}),
            ),
            call(2, "duscope_top", &json!({"cursor": "--files"})),
            call(3, "duscope_stale", &json!({"older_than": "-1d"})),
        ],
    );
    // A glob that matches no path.
    let globbed = served.result(1);
    assert_eq!(globbed["isError"], false, "{globbed}");
    assert_eq!(globbed["structuredContent"]["returned_count"], 0);
    // The verb reads each value, and refuses it as what it is.
    assert_eq!(
        served.result(2)["structuredContent"]["error"]["code"],
        "invalid_cursor"
    );
    let age = &served.result(3)["structuredContent"]["error"];
    assert_eq!(age["code"], "usage");
    assert!(
        age["message"].as_str().unwrap().contains("--older-than"),
        "{age}"
    );
}

/// `duscope_top` with `older_than` lists only the rows whose modification
/// time is before the cutoff, each one `top --older-than` lists from the same
/// saved scan; a value the verb refuses is its usage error, byte for byte.
#[test]
fn p3_mcp_04_top_older_than_lists_only_rows_older_than_the_cutoff() {
    let env = TestEnv::new();
    let (home, id) = saved_home(&env);
    // Two fields, so that 50 rows stay under the server's --max-chars.
    let rows = json!({"files": true, "fields": ["path", "max_mtime"], "limit": 50});
    let mut aged = rows.clone();
    aged["older_than"] = json!("1y");
    let served = serve(
        &env,
        &roots(&[&home]),
        &[
            call(1, "duscope_top", &aged),
            call(2, "duscope_top", &rows),
            call(3, "duscope_top", &json!({"older_than": "6m"})),
            call(4, "duscope_top", &json!({"older_than": "soon"})),
        ],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    let old = &result["structuredContent"];
    assert_eq!(old["scan"]["id"], id.as_str());
    assert_eq!(
        structured_content(served.line(1)),
        cli_json(
            &env,
            &line(
                "top --no-scan --files --older-than=1y --fields=path,max_mtime --limit=50",
                &home
            )
        )
    );
    // A file row's max_mtime is its own modification time.
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    let cutoff = now - timegrammar::parse_age("1y").unwrap();
    let mtime = |entry: &Value| {
        timegrammar::parse_date(entry["max_mtime"].as_str().unwrap())
            .unwrap()
            .ns
    };
    let paths = |entries: Vec<&Value>| -> Vec<String> {
        entries
            .iter()
            .map(|entry| entry["path"].as_str().unwrap().to_owned())
            .collect()
    };
    let listed: Vec<&Value> = old["entries"].as_array().unwrap().iter().collect();
    assert!(!listed.is_empty(), "{old}");
    assert!(listed.iter().all(|entry| mtime(entry) < cutoff), "{old}");
    // Without it the newer files are listed too; the older ones among them
    // are the largest the call listed, in the same order.
    let all = &served.result(2)["structuredContent"];
    let (older, newer): (Vec<&Value>, Vec<&Value>) = all["entries"]
        .as_array()
        .unwrap()
        .iter()
        .partition(|entry| mtime(entry) < cutoff);
    assert!(!newer.is_empty(), "{all}");
    assert!(
        old["total_count"].as_u64().unwrap() < all["total_count"].as_u64().unwrap(),
        "{old} {all}"
    );
    let older = paths(older);
    assert!(!older.is_empty(), "{all}");
    assert_eq!(paths(listed)[..older.len()], older[..]);
    // m is refused as ambiguous, and a word is no age: the verb's usage
    // error, as the command line gives it.
    for (call_id, value) in [(3, "6m"), (4, "soon")] {
        let result = served.result(call_id);
        assert_eq!(result["isError"], true, "{value}: {result}");
        assert_eq!(
            result["structuredContent"]["error"]["code"], "usage",
            "{value}: {result}"
        );
        assert_eq!(
            structured_content(served.line(call_id)),
            cli_json(
                &env,
                &line(&format!("top --no-scan --older-than={value}"), &home)
            ),
            "{value}"
        );
    }
}

#[test]
fn p3_mcp_04_scan_reuse_prints_a_saved_scan_of_the_path_younger_than_age() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let id = save(&env, &root);
    let scan = |flags: &[&str], path: &Path| -> Value {
        let out = env
            .cmd()
            .arg("scan")
            .args(flags)
            .arg(path)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{flags:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let reused = scan(&["--reuse", "1h", "--save"], &root);
    assert_eq!(reused["scan"]["id"], id.as_str(), "{reused}");
    assert_eq!(reused["scan"]["root"], root.display().to_string());
    assert!(
        reused["entries"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    );
    assert_eq!(saved_ids(&env), vec![id.clone()]);
    // Other options, another path, or a scan older than AGE: the tree is
    // scanned, and the scan, unsaved, has no id.
    let fresh: [(&[&str], PathBuf); 4] = [
        (&["--reuse", "1h", "--one-file-system"], root.clone()),
        (&["--reuse", "1h", "--exclude", "*.tmp"], root.clone()),
        (&["--reuse", "1h"], root.join("a")),
        (
            &["--reuse", "1h", "--test-now", "2099-01-01T00:00:00Z"],
            root.clone(),
        ),
    ];
    for (flags, path) in &fresh {
        let scanned = scan(flags, path);
        assert!(scanned["scan"]["id"].is_null(), "{flags:?}: {scanned}");
    }
    let out = env
        .cmd()
        .args(["scan", "--reuse", "soon", "--json"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let bad_age: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(bad_age["error"]["code"], "usage");
    assert_eq!(saved_ids(&env), vec![id]);
}

#[test]
fn p3_mcp_04_scan_reuse_draws_no_treemap_and_opens_no_viewer() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    save(&env, &root);
    for flags in [["--treemap", "always"], ["--interactive", "--plain"]] {
        let out = env
            .cmd()
            .args(["scan", "--reuse", "1h"])
            .args(flags)
            .arg(&root)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{flags:?}: {stderr}");
        assert!(stderr.contains("--reuse"), "{flags:?}: {stderr}");
        assert!(out.stdout.is_empty(), "{flags:?}");
    }
}

#[test]
fn p3_mcp_04_scans_lists_the_scans_of_the_paths_and_under_them() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let at = save(&env, &root);
    let under = save(&env, &root.join("a"));
    let outside = save(&env, &base.join("outside"));
    let above = save(&env, &base);
    let listed = |paths: &[&str]| -> Vec<String> {
        let out = env
            .cmd()
            .current_dir(&base)
            .arg("scans")
            .args(paths)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{paths:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        listed_ids(&serde_json::from_slice(&out.stdout).unwrap())
    };
    assert_eq!(listed(&["root"]), sorted(&[&at, &under]));
    assert_eq!(listed(&["root/a", "outside"]), sorted(&[&under, &outside]));
    // A link is followed to the directory it names.
    assert_eq!(listed(&["root/link"]), vec![outside.clone()]);
    assert_eq!(listed(&[]), sorted(&[&at, &under, &outside, &above]));
    for flags in [&["--prune", "root"][..], &["--check", &at, "root"]] {
        let out = env.cmd().arg("scans").args(flags).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{flags:?}");
    }
}

// P3-MCP-07: the analysis group.

/// `duscope ARGS`, each argument as given.
fn args(parts: &[&dyn AsRef<std::ffi::OsStr>]) -> Vec<OsString> {
    parts.iter().map(|part| part.as_ref().to_owned()).collect()
}

/// `--under=PATH`.
fn under(path: &Path) -> OsString {
    let mut flag = OsString::from("--under=");
    flag.push(path);
    flag
}

/// A statement that counts the files under the path's entry.
const COUNT: &str = "SELECT count(*) AS n FROM files WHERE id BETWEEN :root_id AND :root_last";

/// The analysis group on the fixture tree's `home`, saved as `id`, the
/// server's one root, as [`scan_group_cases`] has the scan group.
fn analysis_group_cases(env: &TestEnv, home: &Path, id: &str) -> Vec<Case> {
    let library = home.join("Library");
    let page = |args: &[OsString]| -> Value { serde_json::from_str(&cli_json(env, args)).unwrap() };
    let first = page(&line("caches --no-scan --min-size=0 --limit=2", home));
    let cursor = first["next_cursor"]
        .as_str()
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let largest = page(&line("top --no-scan --files --limit=1", home));
    let file = PathBuf::from(largest["entries"][0]["path"].as_str().unwrap());
    let sql = format!("--sql={COUNT}");
    vec![
        ("duscope_caches", json!({}), line("caches --no-scan", home)),
        (
            "duscope_caches",
            json!({"scan_id": id, "path": "Library", "by_project": true, "loose": true,
                "min_size": "0", "size": "apparent", "fields": ["project_root", "allocated_bytes"],
                "limit": 3}),
            line(
                &format!(
                    "caches --no-scan --scan {id} --by-project --loose --min-size=0 \
                     --size=apparent --fields=project_root,allocated_bytes --limit=3"
                ),
                &library,
            ),
        ),
        (
            "duscope_caches",
            json!({"min_size": "0", "limit": 2, "cursor": cursor}),
            line(
                &format!("caches --no-scan --min-size=0 --limit=2 --cursor={cursor}"),
                home,
            ),
        ),
        (
            "duscope_explain",
            json!({"path": file}),
            line("explain", &file),
        ),
        (
            "duscope_explain",
            json!({"scan_id": &id[..6], "path": "Library"}),
            line(&format!("explain --scan {id}"), &library),
        ),
        (
            "duscope_query",
            json!({"sql": COUNT}),
            args(&[&"query", &"--no-scan", &"--scan", &id, &sql, &home]),
        ),
        (
            "duscope_query",
            json!({"sql": COUNT, "scan_id": "latest", "path": library}),
            args(&[&"query", &"--no-scan", &"--scan", &id, &sql, &library]),
        ),
        (
            "duscope_schema",
            json!({}),
            line(&format!("schema --scan {id}"), home),
        ),
        (
            "duscope_schema",
            json!({"scan_id": &id[..6], "path": "Library"}),
            line(&format!("schema --scan {id}"), &library),
        ),
        (
            "duscope_schema",
            json!({"envelope": "top"}),
            args(&[&"schema", &"--envelope=top"]),
        ),
        (
            "duscope_diff",
            json!({"old": id, "new": "latest"}),
            args(&[&"diff", &id, &"latest", &under(home)]),
        ),
        (
            "duscope_diff",
            json!({"old": &id[..6], "new": id, "path": "Library", "min_delta": "0", "depth": 2,
                "size": "apparent", "limit": 5}),
            args(&[
                &"diff",
                &id,
                &id,
                &under(&library),
                &"--min-delta=0",
                &"--depth=2",
                &"--size=apparent",
                &"--limit=5",
            ]),
        ),
    ]
}

#[test]
fn p3_mcp_07_each_tool_answers_with_its_verbs_json() {
    let env = TestEnv::new();
    let (home, id) = saved_home(&env);
    let cases = analysis_group_cases(&env, &home, &id);
    for tool in ANALYSIS_GROUP {
        assert!(
            cases.iter().any(|(case, _, _)| *case == tool),
            "{tool} has no case comparing it with its verb"
        );
    }
    let requests: Vec<Value> = cases
        .iter()
        .enumerate()
        .map(|(i, (tool, arguments, _))| call(i as u64 + 1, tool, arguments))
        .collect();
    let served = serve(&env, &roots(&[&home]), &requests);
    for (i, (tool, arguments, args)) in cases.iter().enumerate() {
        let id = i as u64 + 1;
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{tool} {arguments}: {result}");
        assert_eq!(
            structured_content(served.line(id)),
            cli_json(&env, args),
            "{tool} {arguments}"
        );
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            !text.contains("null") && !text.contains('?'),
            "{tool}: {text}"
        );
    }
    assert_eq!(saved_ids(&env), vec![id]);
}

#[test]
fn p3_mcp_07_query_and_schema_read_only_a_scan_inside_the_roots() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let above = save(&env, &base);
    let inside = save(&env, &root);
    let calls = [
        call(1, "duscope_query", &json!({"sql": "SELECT 1 AS one"})),
        call(
            2,
            "duscope_query",
            &json!({"sql": "SELECT 1 AS one", "scan_id": "latest"}),
        ),
        call(3, "duscope_schema", &json!({})),
        call(
            4,
            "duscope_query",
            &json!({"sql": "SELECT 1 AS one", "scan_id": &above[..8]}),
        ),
        call(5, "duscope_schema", &json!({"scan_id": above})),
        call(
            6,
            "duscope_query",
            &json!({"sql": "SELECT 1 AS one", "path": "/"}),
        ),
    ];
    let served = serve(&env, &roots(&[&root]), &calls);
    // The scan of the root, though the scan above it is as new.
    for id in 1..=3 {
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["structuredContent"]["scan"]["id"], inside.as_str());
    }
    // A scan above the root is not found, as one the roots hide.
    for id in 4..=5 {
        let error = &served.result(id)["structuredContent"]["error"];
        assert_eq!(error["code"], "scan_not_found", "{error}");
    }
    assert_eq!(
        served.result(6)["structuredContent"]["error"]["code"],
        "refused_path"
    );
    // With only a scan above the root, there is nothing to read.
    let served = serve(
        &env,
        &roots(&[&root.join("a")]),
        &[call(1, "duscope_query", &json!({"sql": "SELECT 1 AS one"}))],
    );
    let error = &served.result(1)["structuredContent"]["error"];
    assert_eq!(error["code"], "scan_not_found", "{error}");
}

/// The calls [`p5_sec_13_no_tool_lists_reads_or_pages_a_scan_that_followed_links`]
/// makes under the root `path`: 1-8 read the scan `plain`, or list it
/// alone; 9-14 name the scan `followed`; 15 pages it with `cursor`; 16
/// reads `scan_meta`.
fn followed_scan_calls(path: &str, plain: &str, followed: &str, cursor: &str) -> Vec<Value> {
    let probe = "SELECT count(*) AS n FROM files";
    vec![
        // Each reads the scan that followed no link, or lists it alone.
        call(1, "duscope_scans", &json!({})),
        call(2, "duscope_top", &json!({"path": path, "files": true})),
        call(3, "duscope_summary", &json!({"path": path})),
        call(4, "duscope_query", &json!({"sql": probe})),
        call(
            5,
            "duscope_query",
            &json!({"sql": probe, "scan_id": "latest"}),
        ),
        call(6, "duscope_schema", &json!({})),
        call(7, "duscope_explain", &json!({"path": path})),
        call(8, "duscope_diff", &json!({"old": plain, "new": "latest"})),
        // Each names the scan that followed links: not found, as one the
        // roots hide.
        call(
            9,
            "duscope_top",
            &json!({"path": path, "files": true, "scan_id": followed}),
        ),
        call(
            10,
            "duscope_top",
            &json!({"path": path, "files": true, "scan_id": &followed[..6]}),
        ),
        call(
            11,
            "duscope_query",
            &json!({"sql": probe, "scan_id": followed}),
        ),
        call(12, "duscope_schema", &json!({"scan_id": followed})),
        call(
            13,
            "duscope_explain",
            &json!({"path": path, "scan_id": followed}),
        ),
        call(14, "duscope_diff", &json!({"old": followed, "new": plain})),
        // A cursor that pages it, as a shell issued one.
        call(
            15,
            "duscope_top",
            &json!({"path": path, "files": true, "limit": 1, "cursor": cursor}),
        ),
        // Any scan's options and root as given, which may name places
        // outside the roots.
        call(
            16,
            "duscope_query",
            &json!({"sql": "SELECT value FROM scan_meta WHERE key = 'options'"}),
        ),
    ]
}

/// A saved scan taken with `--follow-symlinks` holds, below a link within
/// its root, the tree the link leads to, here `outside/secret`: no tool
/// lists it, reads it or pages it, whether it is named by id, by prefix or
/// in a cursor, or would be the newest scan. The tools read the older scan
/// of the root that followed no link. From a shell it reads as before.
#[test]
fn p5_sec_13_no_tool_lists_reads_or_pages_a_scan_that_followed_links() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let plain = save_with(&env, &root, &["--test-now", "2036-12-31T00:00:00Z"]);
    let followed = save_with(&env, &root, &["--follow-symlinks"]);
    let shell = |limit: &str| -> Value {
        let line = args(&[
            &"top",
            &"--files",
            &"--no-scan",
            &"--scan",
            &followed,
            &"--limit",
            &limit,
            &root,
        ]);
        serde_json::from_str(&cli_json(&env, &line)).unwrap()
    };
    assert!(
        shell("10").to_string().contains("secret"),
        "{}",
        shell("10")
    );
    let cursor = shell("1")["next_cursor"].as_str().unwrap().to_owned();
    let path = root.to_str().unwrap();
    let calls = followed_scan_calls(path, &plain, &followed, &cursor);
    let served = serve(&env, &roots(&[&root]), &calls);
    assert_eq!(
        listed_ids(&served.result(1)["structuredContent"]),
        [plain.as_str()]
    );
    for id in 2..=7 {
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{id}: {result}");
        assert_eq!(
            result["structuredContent"]["scan"]["id"],
            plain.as_str(),
            "{id}: {result}"
        );
    }
    let diff = served.result(8);
    assert_eq!(diff["isError"], false, "{diff}");
    assert_eq!(
        diff["structuredContent"]["diff"]["new_scan"],
        plain.as_str(),
        "{diff}"
    );
    for id in 9..=14 {
        let error = &served.result(id)["structuredContent"]["error"];
        assert_eq!(error["code"], "scan_not_found", "{id}: {error}");
    }
    let error = &served.result(15)["structuredContent"]["error"];
    assert_eq!(error["code"], "invalid_cursor", "{error}");
    let error = &served.result(16)["structuredContent"]["error"];
    assert_eq!(error["code"], "sql_denied", "{error}");
    for id in 1..=16 {
        let line = served.line(id);
        assert!(!line.contains("secret"), "{id}: {line}");
        if !(9..=14).contains(&id) {
            assert!(!line.contains(&followed), "{id}: {line}");
        }
    }
    // With / among the roots, beside another or alone, nothing lies outside
    // them: the scan is listed and read as from a shell.
    let everything = Path::new("/");
    for server_roots in [vec![everything, root.as_path()], vec![everything]] {
        let served = serve(
            &env,
            &roots(&server_roots),
            &[
                call(1, "duscope_scans", &json!({})),
                call(
                    2,
                    "duscope_top",
                    &json!({"path": path, "files": true, "scan_id": followed}),
                ),
            ],
        );
        assert_eq!(
            listed_ids(&served.result(1)["structuredContent"]),
            sorted(&[&plain, &followed])
        );
        assert!(served.line(2).contains("secret"), "{}", served.line(2));
    }
}

/// A saved scan's root as given names, in a tool call, only what a client
/// could name: a spelling the server's walk of the roots would serve as a
/// path a client sent. A person who scanned through a link out of the
/// roots and back in, a link beside the root, a path relative to a
/// directory outside the roots, or one with `..`, sees that spelling from a
/// shell; a client sees the scan's root. A spelling through a link in a
/// directory above the root, through which a client may name a path, is
/// given as typed.
#[test]
fn p5_sec_13_a_tool_shows_no_root_as_given_outside_the_roots() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let alias = base.join("alias");
    symlink(&root, &alias).unwrap();
    let through_alias = save_with(&env, &alias, &["--test-now", "2036-12-30T00:00:00Z"]);
    // A link in a directory beside the root, which lies neither under nor
    // above it, and a link out of the roots that comes back in.
    std::fs::create_dir(base.join("beside")).unwrap();
    let beside = base.join("beside/alias");
    symlink(&root, &beside).unwrap();
    let through_beside = save_with(&env, &beside, &["--test-now", "2036-12-27T00:00:00Z"]);
    symlink(&root, base.join("outside/back")).unwrap();
    let out_and_back = root.join("link/back");
    let through_out_and_back =
        save_with(&env, &out_and_back, &["--test-now", "2036-12-26T00:00:00Z"]);
    let out = env
        .cmd()
        .current_dir(&base)
        .args(["scan", "root", "--save", "--json"])
        .args(["--test-now", "2036-12-31T00:00:00Z"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let by_name: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(by_name["scan"]["root_as_given"], "root", "{by_name}");
    let by_name = by_name["scan"]["id"].as_str().unwrap().to_owned();
    // A spelling with `..`: one that climbs through a directory outside the
    // roots and back, and one that never leaves the root. A path a client
    // sends may hold neither.
    let climbs = root.join("../outside/../root");
    let through_outside = save_with(&env, &climbs, &["--test-now", "2036-12-29T00:00:00Z"]);
    let stays = root.join("a/..");
    let up_and_back = save_with(&env, &stays, &["--test-now", "2036-12-28T00:00:00Z"]);
    let exact = save(&env, &root);
    let given = |id: &str, server_roots: &[&Path]| -> Value {
        let arguments = json!({"path": root, "scan_id": id});
        let served = serve(
            &env,
            &roots(server_roots),
            &[call(1, "duscope_summary", &arguments)],
        );
        let result = served.result(1);
        assert_eq!(result["isError"], false, "{result}");
        result["structuredContent"]["scan"]["root_as_given"].clone()
    };
    let shell = |id: &str| -> Value {
        let line = args(&[&"summary", &"--no-scan", &"--scan", &id, &root]);
        let envelope: Value = serde_json::from_str(&cli_json(&env, &line)).unwrap();
        envelope["scan"]["root_as_given"].clone()
    };
    // A spelling a client could not send: through a link out of the roots
    // and back in (under the root by its name, but an entry of a directory
    // outside it), through a link beside the root, or with `..`.
    for (id, spelling) in [
        (&through_out_and_back, &out_and_back),
        (&through_beside, &beside),
        (&through_outside, &climbs),
        (&up_and_back, &stays),
    ] {
        assert_eq!(shell(id), spelling.to_str().unwrap());
        assert_eq!(given(id, &[&root]), root.to_str().unwrap(), "{spelling:?}");
    }
    // A link in a directory above the root is read where it lies, as a
    // client's path through it would be.
    assert_eq!(shell(&through_alias), alias.to_str().unwrap());
    assert_eq!(given(&through_alias, &[&root]), alias.to_str().unwrap());
    assert_eq!(shell(&by_name), "root");
    assert_eq!(given(&by_name, &[&root]), root.to_str().unwrap());
    assert_eq!(given(&exact, &[&root]), root.to_str().unwrap());
    // With the link's directory a root too, the spelling lies under one.
    assert_eq!(
        given(&through_alias, &[&root, &base]),
        alias.to_str().unwrap()
    );
    // A server with / among its roots has nothing outside: it gives each
    // spelling, relative ones too, and its query reads scan_meta, as a
    // shell does.
    let everything = Path::new("/");
    for server_roots in [vec![everything], vec![everything, root.as_path()]] {
        assert_eq!(given(&by_name, &server_roots), "root");
        for (id, spelling) in [
            (&through_alias, &alias),
            (&through_beside, &beside),
            (&through_out_and_back, &out_and_back),
            (&through_outside, &climbs),
        ] {
            assert_eq!(given(id, &server_roots), spelling.to_str().unwrap());
        }
    }
    let statement = "SELECT CAST(value AS TEXT) AS v FROM scan_meta WHERE key = 'root_as_given'";
    let served = serve(
        &env,
        &roots(&[everything]),
        &[call(
            1,
            "duscope_query",
            &json!({"sql": statement, "scan_id": through_alias}),
        )],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        result["structuredContent"]["result"]["rows"][0][0],
        alias.to_str().unwrap(),
        "{result}"
    );
}

/// A spelling through a link out of the roots and back in is given, in a
/// tool call, as the scan's root, and stays so once the link has changed:
/// removed, a directory in its place, or a link to a directory inside that
/// holds an entry of the same name. The server's walk then takes the parts
/// after it by name, or reads them in that directory, and ends under the
/// root, but not at the scan's root: the names after the link were entries
/// of the directory outside it led to. A spelling that still leads to the
/// scan's root, through a link within the root, is given as typed.
#[test]
fn p5_sec_13_a_spelling_whose_link_has_changed_since_the_scan_is_given_as_the_root() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let target = root.join("a");
    symlink(&target, base.join("outside/back-to-a")).unwrap();
    let link = root.join("link");
    let out_and_back = link.join("back-to-a");
    let through_out = save_with(&env, &out_and_back, &["--test-now", "2036-12-30T00:00:00Z"]);
    let inside = root.join("to-a");
    symlink(&target, &inside).unwrap();
    let through_inside = save_with(&env, &inside, &["--test-now", "2036-12-29T00:00:00Z"]);
    let given = |id: &str| -> Value {
        let arguments = json!({"path": target, "scan_id": id});
        let served = serve(
            &env,
            &roots(&[&root]),
            &[call(1, "duscope_summary", &arguments)],
        );
        let result = served.result(1);
        assert_eq!(result["isError"], false, "{result}");
        result["structuredContent"]["scan"]["root_as_given"].clone()
    };
    let (target, inside) = (target.to_str().unwrap(), inside.to_str().unwrap());
    let check = |change: &str| {
        assert_eq!(given(&through_out), target, "{change}");
        assert_eq!(given(&through_inside), inside, "{change}");
    };
    check("the link in place");
    std::fs::remove_file(&link).unwrap();
    check("the link removed");
    std::fs::create_dir(&link).unwrap();
    check("a directory in its place");
    std::fs::remove_dir(&link).unwrap();
    std::fs::create_dir_all(root.join("a/back-to-a")).unwrap();
    symlink(target, &link).unwrap();
    check("a link to a directory inside");
    let from_shell = args(&[&"summary", &"--no-scan", &"--scan", &through_out, &target]);
    let envelope: Value = serde_json::from_str(&cli_json(&env, &from_shell)).unwrap();
    assert_eq!(
        envelope["scan"]["root_as_given"],
        out_and_back.to_str().unwrap()
    );
}

/// `explain --json` of `path` from a shell, reading the saved scan `scan`
/// or the newest: the scan it read, its handle and `freeable_now_bytes`.
fn explained(env: &TestEnv, path: &Path, scan: Option<&str>) -> (String, String, u64) {
    let mut line = line("explain", path);
    if let Some(scan) = scan {
        line.extend(["--scan".into(), scan.into()]);
    }
    let facts: Value = serde_json::from_str(&cli_json(env, &line)).unwrap();
    (
        facts["scan"]["id"].as_str().unwrap().to_owned(),
        facts["result"]["handle"].as_str().unwrap().to_owned(),
        facts["result"]["freeable_now_bytes"].as_u64().unwrap(),
    )
}

/// A handle names the saved scan `explain` read. One a shell's `explain`
/// issued while a scan that followed links was the newest, as a server
/// before this check would have too, plans nothing through
/// `duscope_delete`: its scan is not found, as one the roots hide. A handle
/// on the scan that followed none plans as before. Nothing moves.
#[test]
fn p5_sec_13_duscope_delete_plans_nothing_from_a_handle_on_a_scan_that_followed_links() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let plain = save_with(&env, &root, &["--test-now", "2036-12-31T00:00:00Z"]);
    let followed = save_with(&env, &root, &["--follow-symlinks"]);
    let file = root.join("a/file");
    let (read, on_followed, frees_followed) = explained(&env, &file, None);
    assert_eq!(read, followed);
    let (read, on_plain, frees_plain) = explained(&env, &file, Some(&plain));
    assert_eq!(read, plain);
    let delete = |id: u64, handle: &str, frees: u64| {
        call(
            id,
            "duscope_delete",
            &json!({"items": [{"path": file, "handle": handle, "expect_bytes": frees}], "dry_run": true}),
        )
    };
    let mut flags = roots(&[&root]);
    flags.push("--allow-delete".into());
    let served = serve(
        &env,
        &flags,
        &[
            delete(1, &on_followed, frees_followed),
            delete(2, &on_plain, frees_plain),
        ],
    );
    let error = &served.result(1)["structuredContent"]["error"];
    assert_eq!(error["code"], "scan_not_found", "{error}");
    assert!(!served.line(1).contains("secret"), "{}", served.line(1));
    let planned = served.result(2);
    assert_eq!(planned["isError"], false, "{planned}");
    assert_eq!(
        planned["structuredContent"]["scan"]["id"],
        plain.as_str(),
        "{planned}"
    );
    assert_eq!(
        planned["structuredContent"]["result"]["trashed_count"], 0,
        "{planned}"
    );
    assert!(file.exists());
}

/// An import records no flag of the scan its file came from. A
/// `--follow-symlinks` scan exported and imported again is saved as a scan
/// of its root that followed no link, and the tools list it and read it,
/// the tree its link led to included, while the scan itself stays hidden.
/// No tool imports: only the person's own `import` makes one. SECURITY.md
/// and docs/mcp.md state this limit.
#[test]
fn p5_sec_13_an_import_is_read_as_its_root_says_whatever_its_scan_followed() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let followed = save_with(&env, &root, &["--follow-symlinks"]);
    let file = env.tmp_dir().join("followed.ncdu.json");
    let out = env
        .cmd()
        .args(["export", "--scan", &followed, "--format", "ncdu", "-o"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let line = args(&[&"import", &file]);
    let imported: Value = serde_json::from_str(&cli_json(&env, &line)).unwrap();
    let imported = imported["scan"]["id"].as_str().unwrap().to_owned();
    let path = root.to_str().unwrap();
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_scans", &json!({})),
            call(
                2,
                "duscope_top",
                &json!({"path": path, "files": true, "scan_id": imported}),
            ),
            call(
                3,
                "duscope_top",
                &json!({"path": path, "files": true, "scan_id": followed}),
            ),
        ],
    );
    assert_eq!(
        listed_ids(&served.result(1)["structuredContent"]),
        [imported.as_str()]
    );
    let read = served.result(2);
    assert_eq!(read["isError"], false, "{read}");
    assert!(served.line(2).contains("secret"), "{}", served.line(2));
    let error = &served.result(3)["structuredContent"]["error"];
    assert_eq!(error["code"], "scan_not_found", "{error}");
}

/// An import's root is the one its file gives. One that holds `..`,
/// `<root>/../outside` as a file may give it, or `../outside` imported
/// from the root, lies under the root by its name while it says
/// `outside`, a directory outside the roots: no tool lists it or reads it,
/// by id or by default, as a path a client sends is refused for a `..`.
/// From a shell it is listed as any import.
#[test]
fn p5_sec_13_an_import_whose_root_climbs_out_of_the_roots_is_hidden() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let plain = save(&env, &root);
    let mut imported = Vec::new();
    for (name, given, from) in [
        ("climbs.json", root.join("../outside"), &base),
        ("relative.json", PathBuf::from("../outside"), &root),
    ] {
        let file = env.tmp_dir().join(name);
        let export = json!([1, 2, {"progname": "ncdu", "progver": "2.4", "timestamp": 2_114_380_800},
            [{"name": given, "asize": 4096, "dsize": 4096},
             {"name": "payroll-secret", "asize": 40_960, "dsize": 40_960}]]);
        std::fs::write(&file, export.to_string()).unwrap();
        let out = env
            .cmd()
            .current_dir(from)
            .arg("import")
            .arg(&file)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
        imported.push(envelope["scan"]["id"].as_str().unwrap().to_owned());
    }
    let shell: Value = serde_json::from_str(&cli_json(&env, &args(&[&"scans"]))).unwrap();
    assert_eq!(
        listed_ids(&shell),
        sorted(&[plain.as_str(), imported[0].as_str(), imported[1].as_str()])
    );
    let probe = "SELECT count(*) AS n FROM files";
    let mut calls = vec![call(1, "duscope_scans", &json!({}))];
    for (n, id) in (2..).step_by(2).zip(&imported) {
        calls.push(call(
            n,
            "duscope_top",
            &json!({"files": true, "scan_id": id}),
        ));
        calls.push(call(
            n + 1,
            "duscope_query",
            &json!({"sql": probe, "scan_id": id}),
        ));
    }
    calls.push(call(6, "duscope_top", &json!({"files": true})));
    let served = serve(&env, &roots(&[&root]), &calls);
    assert_eq!(
        listed_ids(&served.result(1)["structuredContent"]),
        [plain.as_str()]
    );
    for n in 2..=5 {
        let error = &served.result(n)["structuredContent"]["error"];
        assert_eq!(error["code"], "scan_not_found", "{n}: {error}");
    }
    assert_eq!(served.result(6)["isError"], false, "{}", served.line(6));
    for n in 1..=6 {
        assert!(!served.line(n).contains("payroll"), "{}", served.line(n));
    }
}

/// P5-SEC-11: a saved scan of a chain of 300
/// directories whose names are 16,300 bytes each (a crafted file may
/// have the names share one overflow chain, which changes
/// nothing here: each is refused when it is first read), is refused
/// `index_corrupt` by `top --files` and by `duscope_top` alike, at the
/// first name read: no name past 4 KiB is read, and none below the root
/// past 1 KiB is kept. Before, the paths of the chain's files took the
/// square of its depth in names: 1.2 GB for `top --files`, 24.5 MB of
/// reply over MCP.
#[test]
fn p5_sec_11_a_chain_of_long_names_is_refused_by_top_and_its_tool() {
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap().join("chain");
    let deepest = (0..300).fold(root.clone(), |path, _| path.join("d"));
    std::fs::create_dir_all(&deepest).unwrap();
    std::fs::write(deepest.join("f"), vec![0u8; 10_000]).unwrap();
    let id = save(&env, &root);
    let db = rusqlite::Connection::open(env.index_dir().join(format!("scans/{id}.db"))).unwrap();
    let renamed = db
        .execute(
            "UPDATE dirs SET name = CAST(substr(printf('D%06d', id) \
             || replace(hex(zeroblob(8150)), '0', 'a'), 1, 16300) AS BLOB) WHERE id > 0",
            [],
        )
        .unwrap();
    assert_eq!(renamed, 300);
    drop(db);
    let served = serve(
        &env,
        &roots(&[&root]),
        &[call(
            1,
            "duscope_top",
            &json!({"path": root, "files": true}),
        )],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], true, "{result}");
    let error = &result["structuredContent"]["error"];
    assert_eq!(error["code"], "index_corrupt", "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("string or blob too big"),
        "{error}"
    );
    let out = env
        .cmd()
        .args(["top", "--files", "--no-scan", "--json"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(out.stdout.len() < 4096, "{} bytes", out.stdout.len());
    assert_eq!(
        structured_content(served.line(1)),
        String::from_utf8(out.stdout)
            .unwrap()
            .trim_end_matches('\n')
    );
}

/// A saved scan dated in the future is never the one a tool reads
/// when the call names none: the honest scan of the same root is.
#[test]
fn p5_sec_11_a_tool_never_reads_a_scan_dated_in_the_future() {
    let env = TestEnv::new();
    let (home, honest) = saved_home(&env);
    let ahead = save_with(&env, &home, &["--test-now", "2099-01-01T00:00:00Z"]);
    assert_ne!(ahead, honest);
    let served = serve(
        &env,
        &roots(&[&home]),
        &[call(1, "duscope_query", &json!({"sql": "SELECT 1 AS one"}))],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["scan"]["id"], honest.as_str());
}

#[test]
fn p3_mcp_07_a_hostile_statement_is_refused_through_the_tool_as_through_the_verb() {
    let env = TestEnv::new();
    let (home, id) = saved_home(&env);
    let file = env.index_dir().join(format!("scans/{id}.db"));
    let before = std::fs::read(&file).unwrap();
    let statements = [
        "DELETE FROM files",
        "DROP TABLE files",
        "CREATE TEMP TABLE t (x)",
        "ATTACH '/tmp/duscope-attach.db' AS other",
        "PRAGMA writable_schema = 1",
        "SELECT * FROM sqlite_master",
        "SELECT load_extension('/tmp/x')",
        "SELECT readfile('/etc/passwd')",
        "SELECT 1; DROP TABLE files",
        "VACUUM INTO '/tmp/duscope-vacuum.db'",
        "SELEC 1",
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c",
    ];
    let requests: Vec<Value> = statements
        .iter()
        .enumerate()
        .map(|(i, sql)| call(i as u64 + 1, "duscope_query", &json!({"sql": sql})))
        .collect();
    let served = serve(&env, &roots(&[&home]), &requests);
    for (i, sql) in statements.iter().enumerate() {
        let result = served.result(i as u64 + 1);
        assert_eq!(result["isError"], true, "{sql}: {result}");
        let flag = format!("--sql={sql}");
        assert_eq!(
            structured_content(served.line(i as u64 + 1)),
            cli_json(
                &env,
                &args(&[&"query", &"--no-scan", &"--scan", &id, &flag, &home])
            ),
            "{sql}"
        );
    }
    assert_eq!(
        served.result(statements.len() as u64)["structuredContent"]["error"]["code"],
        "sql_timeout"
    );
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn p5_core_14_many_statements_are_refused_and_the_server_lives() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let many = ["SELECT 1;".repeat(11_000), "VACUUM;".repeat(14_285)];
    let served = serve(
        &env,
        &roots(&[&home]),
        &[
            call(1, "duscope_query", &json!({"sql": many[0]})),
            call(2, "duscope_query", &json!({"sql": many[1]})),
            call(3, "duscope_query", &json!({"sql": "SELECT 1 AS one"})),
        ],
    );
    for id in 1..=2 {
        let error = &served.result(id)["structuredContent"]["error"];
        assert_eq!(error["code"], "sql_denied", "{error}");
    }
    assert_eq!(served.result(3)["isError"], false);
    assert_eq!(served.output.status.code(), Some(0), "{}", served.stderr);
}

/// The calls behind it are answered too: hours of `ltrim` end at its
/// deadline.
#[test]
fn p5_core_14_a_statement_of_hours_ends_at_its_deadline_and_holds_up_no_call() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    // `printf` alone makes the longest value on macOS only.
    let ltrim = "ltrim(printf('%.*c', 999999, 'a') || 'a', printf('%.*c', 83332, 'b') || 'a')";
    let hours = format!("SELECT {}", vec![ltrim; 100].join(", "));
    let served = serve(
        &env,
        &roots(&[&home]),
        &[
            call(1, "duscope_query", &json!({"sql": hours})),
            call(2, "duscope_scans", &json!({})),
            call(3, "duscope_query", &json!({"sql": "SELECT 1 AS one"})),
        ],
    );
    let error = &served.result(1)["structuredContent"]["error"];
    assert_eq!(error["code"], "sql_timeout", "{error}");
    for id in 2..=3 {
        assert_eq!(served.result(id)["isError"], false);
    }
}

#[test]
fn p5_core_14_past_the_calls_deadline_the_hint_names_the_statements_own() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let served = serve_with_env(
        &env,
        &[("DUSCOPE_TEST_MCP_DEADLINE_MS", "0")],
        &roots(&[&home]),
        &[call(1, "duscope_query", &json!({"sql": "SELECT 1"}))],
    );
    let error = &served.result(1)["structuredContent"]["error"];
    assert_eq!(error["code"], "deadline_exceeded", "{error}");
    assert_eq!(
        error["hint"],
        "Call duscope_query again with a narrower statement, or run duscope query in a terminal, \
         where --timeout gives a statement up to 60 s"
    );
}

/// A statement that runs on long after its answer at its 5 s deadline (24 s
/// in all in a debug build on arm64 macOS), holding about `mb` MB of
/// `SQLite`'s 256 MiB meanwhile.
fn left_running(mb: u32) -> String {
    let n = 50_000;
    let blob = |pair: &str| {
        format!(
            "CAST(x'ec' || x'{:08x}' || CAST(replace(printf('%.*c', {n}, 'q'), 'q', x'{pair}') \
             AS BLOB) AS BLOB)",
            3 * n
        )
    };
    format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {mb}), \
         big(v) AS MATERIALIZED (SELECT printf('%.*c', 999000, 'x') || i FROM n), \
         t(a, b) AS MATERIALIZED (SELECT {}, {}) \
         SELECT (SELECT count(*) FROM big), length(jsonb_patch(a, b)) FROM t",
        blob("176100"),
        blob("177a00"),
    )
}

/// A statement answered at its deadline runs on, holding `SQLite`'s memory,
/// whose limit is the process's: the calls behind it wait for it to end,
/// within their own deadlines, and never meet it running. A statement
/// behind it finds it ended (without the wait, it waits its own 5 s for it
/// and is refused); a save behind it has its memory (without the wait, it
/// fails "out of memory" once the statement leaves less than it sorts).
#[test]
fn p5_core_14_a_call_behind_a_statement_still_running_waits_for_its_memory() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let many = env.work_dir().canonicalize().unwrap().join("many");
    for d in 0..100 {
        let dir = many.join(format!("d{d}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..300 {
            std::fs::write(dir.join(format!("f{f}")), b"").unwrap();
        }
    }
    let served = serve(
        &env,
        &roots(&[&home, &many]),
        &[
            call(
                1,
                "duscope_query",
                &json!({"sql": left_running(205), "path": home}),
            ),
            call(2, "duscope_scan", &json!({"root": many})),
            call(3, "duscope_caches", &json!({"path": many})),
            call(
                4,
                "duscope_query",
                &json!({"sql": "SELECT 1 AS one", "path": home}),
            ),
        ],
    );
    let error = &served.result(1)["structuredContent"]["error"];
    assert_eq!(error["code"], "sql_timeout", "{error}");
    for id in 2..=4 {
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{result}");
    }
}

/// One still waiting for it at its deadline never runs, and is told why.
#[test]
fn p5_core_14_a_call_out_of_time_behind_a_statement_still_running_is_told_it_did_not_run() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let served = serve_with_env(
        &env,
        &[("DUSCOPE_TEST_MCP_DEADLINE_MS", "1000")],
        &roots(&[&home]),
        &[
            call(
                1,
                "duscope_query",
                &json!({"sql": left_running(1), "path": home}),
            ),
            call(2, "duscope_scans", &json!({})),
        ],
    );
    let error = &served.result(1)["structuredContent"]["error"];
    assert_eq!(error["code"], "deadline_exceeded", "{error}");
    let error = &served.result(2)["structuredContent"]["error"];
    assert_eq!(error["code"], "deadline_exceeded", "{error}");
    assert_eq!(
        error["message"],
        "duscope_scans did not run by its deadline of 1 second: a statement an earlier \
         duscope_query call left running had not ended"
    );
    assert_eq!(
        error["hint"],
        "Call duscope_scans again once that statement has ended, which can take minutes"
    );
}

#[test]
fn p3_mcp_07_diff_compares_under_a_path_inside_the_roots() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let old = save(&env, &base);
    std::fs::write(base.join("outside/secret"), vec![0u8; 2_000_000]).unwrap();
    std::fs::write(root.join("a/grown"), vec![0u8; 3_000_000]).unwrap();
    let new = save(&env, &base);
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_diff", &json!({"old": old, "new": new})),
            call(
                2,
                "duscope_diff",
                &json!({"old": old, "new": new, "path": base}),
            ),
            call(3, "duscope_diff", &json!({"old": "0000", "new": new})),
            call(
                4,
                "duscope_diff",
                &json!({"old": env.index_dir().join(format!("scans/{old}.db")), "new": new}),
            ),
        ],
    );
    // The scans of the parent are compared at the root: the file grown
    // outside it is not seen.
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    let envelope = &result["structuredContent"];
    assert_eq!(envelope["query"]["path"], root.display().to_string());
    let paths: Vec<&str> = envelope["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(
        paths.iter().all(|path| Path::new(path).starts_with(&root)),
        "{paths:?}"
    );
    assert!(
        paths.contains(&root.join("a/grown").to_str().unwrap()),
        "{paths:?}"
    );
    assert_eq!(
        structured_content(served.line(1)),
        cli_json(&env, &args(&[&"diff", &old, &new, &under(&root)]))
    );
    for (id, code) in [
        (2, "refused_path"),
        (3, "scan_not_found"),
        (4, "refused_path"),
    ] {
        let error = &served.result(id)["structuredContent"]["error"];
        assert_eq!(error["code"], code, "{id}: {error}");
    }
}

#[test]
fn p3_mcp_07_explain_reads_the_path_as_it_is_without_a_saved_scan() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let file = root.join("a/file");
    let served = serve(
        &env,
        &roots(&[&root]),
        &[call(1, "duscope_explain", &json!({"path": file}))],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        result["structuredContent"]["result"]["path"],
        file.display().to_string()
    );
    assert_eq!(
        structured_content(served.line(1)),
        cli_json(&env, &line("explain", &file))
    );
    assert!(saved_ids(&env).is_empty());
}

// P3-MCP-05.

/// `serve` with the environment variables `vars` set for the server.
fn serve_with_env(
    env: &TestEnv,
    vars: &[(&str, &str)],
    args: &[OsString],
    requests: &[Value],
) -> Served {
    let mut command = env.cmd();
    command
        .arg("mcp")
        .args(args)
        .env("DUSCOPE_TEST_MCP_TOOLS", "1")
        .envs(vars.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for request in requests {
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    Served {
        lines: String::from_utf8(output.stdout.clone())
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        output,
    }
}

/// A tree of 40 directories of 50 files each under the work directory,
/// canonical.
fn wide_tree(env: &TestEnv) -> PathBuf {
    let root = env.work_dir().canonicalize().unwrap().join("wide");
    for dir in 0..40 {
        let dir = root.join(format!("d{dir}"));
        std::fs::create_dir_all(&dir).unwrap();
        for file in 0..50 {
            std::fs::write(dir.join(format!("f{file}")), b"x").unwrap();
        }
    }
    root
}

#[test]
fn p3_mcp_05_two_scans_of_one_root_serialise_and_the_second_reuses_the_first() {
    let env = TestEnv::new();
    let root = wide_tree(&env);
    let reuse = json!({"root": root, "max_age": "1h"});
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_scan", &reuse),
            call(2, "duscope_scan", &reuse),
        ],
    );
    let first = served.result(1);
    let second = served.result(2);
    assert_eq!(first["isError"], false, "{first}");
    assert_eq!(second["isError"], false, "{second}");
    // The second ran once the first had saved its scan, and returned it.
    let id = first["structuredContent"]["scan"]["id"].as_str().unwrap();
    assert_eq!(second["structuredContent"]["scan"]["id"], id);
    assert_eq!(saved_ids(&env), [id]);
    let at = |id: u64| served.lines.iter().position(|line| line == served.line(id));
    assert!(at(1) < at(2), "{:#?}", served.lines);
}

#[test]
fn p3_mcp_05_a_scan_sends_its_progress_before_its_result() {
    let env = TestEnv::new();
    let root = wide_tree(&env);
    let mut scan = call(1, "duscope_scan", &json!({"root": root}));
    scan["params"]["_meta"]["progressToken"] = json!("scan-1");
    let served = serve_with_env(
        &env,
        &[("DUSCOPE_TEST_MCP_PROGRESS_MS", "1")],
        &roots(&[&root]),
        &[scan, call(2, "duscope_scans", &json!({}))],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], false, "{result}");
    let counted = &result["structuredContent"]["scan"];
    let entries = counted["file_count"].as_u64().unwrap() + counted["dir_count"].as_u64().unwrap();
    assert_eq!(entries, 2_041);
    let messages: Vec<Value> = served
        .lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let answered = messages.iter().position(|m| m["id"] == 1).unwrap();
    let mut last = 0;
    for (at, message) in messages.iter().enumerate() {
        if message["method"] != "notifications/progress" {
            continue;
        }
        assert!(at < answered, "progress after the result: {message}");
        let params = &message["params"];
        assert_eq!(params["progressToken"], "scan-1", "{message}");
        let progress = params["progress"].as_u64().unwrap();
        assert!(progress > last && progress <= entries, "{message}");
        last = progress;
    }
    assert!(last > 0, "no progress: {:#?}", served.lines);
    // The call that named no token got none, and progress never reaches
    // stderr.
    assert_eq!(
        messages
            .iter()
            .filter(|m| m["method"] == "notifications/progress")
            .filter(|m| m["params"]["progressToken"] != "scan-1")
            .count(),
        0
    );
    assert!(
        !served.stderr.contains("entries counted"),
        "{}",
        served.stderr
    );
}

#[test]
fn p3_mcp_05_a_call_past_its_deadline_is_deadline_exceeded() {
    let env = TestEnv::new();
    let root = wide_tree(&env);
    let served = serve_with_env(
        &env,
        &[("DUSCOPE_TEST_MCP_DEADLINE_MS", "0")],
        &roots(&[&root]),
        &[
            call(1, "duscope_scan", &json!({"root": root})),
            request(2, "tools/list", &json!({})),
        ],
    );
    let result = served.result(1);
    assert_eq!(result["isError"], true, "{result}");
    let envelope = &result["structuredContent"];
    assert_eq!(envelope["ok"], false);
    assert_eq!(
        envelope["error"],
        json!({
            "code": "deadline_exceeded",
            "message": "duscope_scan ran past its deadline of 0 ms",
            "hint": "Call duscope_scan again on a smaller directory, or run duscope scan in a \
                     terminal, where no deadline applies",
            "retryable": true,
            "fixable_by": "agent",
        })
    );
    assert_eq!(
        result["content"][0]["text"],
        "duscope_scan ran past its deadline of 0 ms. Call duscope_scan again on a smaller \
         directory, or run duscope scan in a terminal, where no deadline applies"
    );
    assert!(served.result(2)["tools"].is_array());
    assert_eq!(served.output.status.code(), Some(0), "{}", served.stderr);
    // The deadline stopped the scan's walk, so it saved nothing; the server
    // exits only once the verb has returned.
    assert!(saved_ids(&env).is_empty(), "{}", served.stderr);
}

#[test]
fn p3_mcp_05_a_cancelled_call_gets_no_response_and_the_next_one_runs() {
    let env = TestEnv::new();
    let root = wide_tree(&env);
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_scan", &json!({"root": root})),
            call(2, "duscope_scan", &json!({"root": root.join("d1")})),
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2}}),
            call(3, "duscope_scans", &json!({})),
            request(4, "tools/list", &json!({})),
        ],
    );
    let ids: Vec<Value> = served
        .lines
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["id"].clone())
        .collect();
    let mut sorted_ids = ids.clone();
    sorted_ids.sort_by_key(Value::as_u64);
    assert_eq!(sorted_ids, [1, 3, 4], "{:#?}", served.lines);
    // The cancelled scan never ran: one scan saved, the one scans lists.
    let first = served.result(1)["structuredContent"]["scan"]["id"].clone();
    assert_eq!(saved_ids(&env), [first.as_str().unwrap()]);
    let listed = &served.result(3)["structuredContent"]["entries"];
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
}

#[test]
fn p3_mcp_05_the_scans_a_dead_client_queued_never_run() {
    let env = TestEnv::new();
    let root = wide_tree(&env);
    let mut child = env
        .cmd()
        .arg("mcp")
        .args(roots(&[&root]))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The client died with three scans sent: nothing reads the server's
    // output, and its input ends.
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().unwrap();
    for (id, dir) in [(1, "d1"), (2, "d2"), (3, "d3")] {
        let scan = call(id, "duscope_scan", &json!({"root": root.join(dir)}));
        writeln!(stdin, "{scan}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The first scan ran and its answer could not be sent; the two queued
    // behind it never started.
    assert_eq!(saved_ids(&env).len(), 1, "{stderr}");
}

// P3-MCP-08.

/// How the panic hook ends a debug build under `DUSCOPE_TEST_PANIC=abort`:
/// the status a shell gives a process `SIGABRT` ended, without the signal.
const TEST_ABORT_STATUS: i32 = 134;

/// What a server ended by `DUSCOPE_TEST_PANIC=abort` wrote: one line a
/// message, the last line whole.
fn messages(stdout: &[u8]) -> Vec<Value> {
    let text = std::str::from_utf8(stdout).unwrap();
    assert!(text.ends_with('\n'), "a partial line: {text:?}");
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}")))
        .collect()
}

/// The acceptance check, short of the abort itself. A debug build unwinds,
/// so `DUSCOPE_TEST_PANIC=abort` stands in for the release build's
/// `panic = "abort"`: the hook runs as it would there, then ends the process
/// with status 134 rather than `SIGABRT`, since on macOS an abort writes a
/// crash report into the account's own `~/Library/Logs/DiagnosticReports`.
/// What this proves: every request owed is answered, in order, with whole
/// lines, before the process ends. What it does not: that the release build
/// runs the hook before it aborts, which Rust's `panic = "abort"` does by
/// design (the hook, then the abort) and no test here runs.
#[test]
fn p3_mcp_08_a_panicking_verb_answers_every_call_before_the_server_ends() {
    let Some((status, stderr)) = every_call_answered_before_the_end("abort") else {
        return;
    };
    assert_eq!(
        status.code(),
        Some(TEST_ABORT_STATUS),
        "{status:?}: {stderr}"
    );
    assert_eq!(status.signal(), None);
}

/// The same server ended by a real `abort()` once the hook has run, which
/// flushes nothing: the answers are already out. Linux alone: on macOS the
/// abort would write a crash report into the account's own
/// `~/Library/Logs/DiagnosticReports`, whatever `HOME` says. Like the test
/// above it runs a debug build, so it does not show the release build's
/// runtime calling the hook.
#[cfg(target_os = "linux")]
#[test]
fn p3_mcp_08_a_real_abort_after_the_hook_ends_the_server_by_sigabrt() {
    const SIGABRT: i32 = 6;
    let Some((status, stderr)) = every_call_answered_before_the_end("sigabrt") else {
        return;
    };
    assert_eq!(status.signal(), Some(SIGABRT), "{status:?}: {stderr}");
    assert_eq!(status.code(), None, "{status:?}: {stderr}");
}

/// How long a server whose verb panicked is given to answer and end.
const SERVER_ENDS_WITHIN: Duration = Duration::from_secs(60);

/// The next part of the output of `server` that its reader sends, `what`,
/// within [`SERVER_ENDS_WITHIN`]; past it the server is killed, and the
/// test fails.
fn sent_in_time(server: &mut Child, read: &mpsc::Receiver<Vec<u8>>, what: &str) -> Vec<u8> {
    read.recv_timeout(SERVER_ENDS_WITHIN).unwrap_or_else(|e| {
        let _ = server.kill();
        panic!("the server's {what} within {SERVER_ENDS_WITHIN:?}: {e}; it was killed");
    })
}

/// How `server`, whose output has ended, ended within
/// [`SERVER_ENDS_WITHIN`]; past it the server is killed, and the test fails.
fn ended_in_time(server: &mut Child) -> ExitStatus {
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = server.try_wait().unwrap() {
            return status;
        }
        if started.elapsed() > SERVER_ENDS_WITHIN {
            let _ = server.kill();
            panic!(
                "the server closed its output but had not ended {SERVER_ENDS_WITHIN:?} later; it was killed"
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether the server offers the fixture tool `test_panic` when asked to:
/// a debug build does, and a release build, which compiles the fixture
/// tools and the test variables out, offers no tool that panics. A server
/// that has not answered and ended within [`SERVER_ENDS_WITHIN`] of its
/// input's end is killed, and the test fails.
fn offers_test_panic(env: &TestEnv, root: &Path) -> bool {
    let mut child = env
        .cmd()
        .arg("mcp")
        .args(roots(&[root]))
        .env("DUSCOPE_TEST_MCP_TOOLS", "panic")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{}", request(1, "tools/list", &json!({}))).unwrap();
    drop(stdin);
    let mut stdout = child.stdout.take().unwrap();
    let (sent, read) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut all = Vec::new();
        stdout.read_to_end(&mut all).unwrap();
        let _ = sent.send(all);
    });
    let written = sent_in_time(&mut child, &read, "answer to tools/list and end");
    reader.join().unwrap();
    ended_in_time(&mut child);
    let messages = messages(&written);
    let [answer] = messages.as_slice() else {
        panic!("one answer to tools/list: {messages:#?}");
    };
    answer["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "test_panic")
}

/// Runs a server with one running and two queued calls whose running verb
/// panics, under `DUSCOPE_TEST_PANIC=<knob>`, and checks that every request
/// owed was answered, in order and in whole lines, and that the panic's
/// message followed on stderr. Returns how the process ended and its stderr;
/// `None`, the test skipped, where the build has no verb that panics. A
/// server that has not answered and ended within [`SERVER_ENDS_WITHIN`] is
/// killed, and the test fails.
fn every_call_answered_before_the_end(knob: &str) -> Option<(ExitStatus, String)> {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let after = base.join("panic-now");
    if !offers_test_panic(&env, &root) {
        eprintln!(
            "skipped: this build offers no test_panic tool (a release build compiles the \
             fixture tools out), so none of its verbs can be made to panic"
        );
        return None;
    }
    let mut child = env
        .cmd()
        .arg("mcp")
        .args(roots(&[&root]))
        .env("DUSCOPE_TEST_MCP_TOOLS", "panic")
        .env("DUSCOPE_TEST_PANIC", knob)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let logged = std::thread::spawn(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });
    let mut stdin = child.stdin.take().unwrap();
    for request in [
        call(1, "test_panic", &json!({"after": after})),
        call(2, "duscope_scans", &json!({})),
        call(3, "test_top", &json!({"path": root})),
        request(4, "tools/list", &json!({})),
    ] {
        writeln!(stdin, "{request}").unwrap();
    }
    // Read on a thread, the first line and then the rest to the end, so
    // that a server that does not answer or end is killed in time.
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let (sent, read) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut first = Vec::new();
        stdout.read_until(b'\n', &mut first).unwrap();
        let _ = sent.send(first);
        let mut rest = Vec::new();
        stdout.read_to_end(&mut rest).unwrap();
        let _ = sent.send(rest);
    });
    // The reader answers tools/list at once, and had queued the two calls
    // before it: the running verb may panic now.
    let first = sent_in_time(&mut child, &read, "first line");
    std::fs::write(&after, b"").unwrap();
    let rest = sent_in_time(&mut child, &read, "end of its output");
    reader.join().unwrap();
    let status = ended_in_time(&mut child);
    drop(stdin);
    let stderr = logged.join().unwrap();
    let written = [first, rest].concat();
    let messages = messages(&written);
    let ids: Vec<&Value> = messages.iter().map(|m| &m["id"]).collect();
    assert_eq!(ids, [4, 1, 2, 3], "{messages:#?}");
    assert!(messages[0]["result"]["tools"].is_array(), "{}", messages[0]);
    assert_eq!(
        messages[1]["error"],
        json!({
            "code": -32603,
            "message": "internal error: test_panic's verb panicked; the server is stopping",
        })
    );
    for (message, tool) in [(&messages[2], "duscope_scans"), (&messages[3], "test_top")] {
        assert_eq!(message["error"]["code"], -32603, "{message}");
        assert_eq!(
            message["error"]["message"],
            format!("internal error: the server is stopping after a panic: {tool} did not run")
        );
    }
    // The panic's own message still reaches stderr, after the answers.
    assert!(
        stderr.contains("test_panic's verb panicked, as its test asked"),
        "{stderr}"
    );
    Some((status, stderr))
}

#[test]
fn p3_mcp_08_where_panics_unwind_the_server_answers_and_goes_on() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let after = base.join("panic-now");
    std::fs::write(&after, b"").unwrap();
    let served = serve_with_env(
        &env,
        &[("DUSCOPE_TEST_MCP_TOOLS", "panic")],
        &roots(&[&root]),
        &[
            call(1, "test_panic", &json!({"after": after})),
            call(2, "duscope_scans", &json!({})),
        ],
    );
    assert_eq!(served.output.status.code(), Some(0), "{}", served.stderr);
    assert_eq!(
        served.response(1)["error"],
        json!({"code": -32603, "message": "internal error: test_panic's verb panicked"})
    );
    assert_eq!(served.result(2)["isError"], false);
    assert!(
        served
            .stderr
            .contains("test_panic's verb panicked, as its test asked"),
        "{}",
        served.stderr
    );
}

// P3-MCP-09.

#[test]
fn p3_mcp_09_a_failed_save_is_index_write_failed_and_no_scan_is_listed() {
    let env = TestEnv::new();
    let root = small_tree(&env).join("root");
    // The index directory's scans/ is a regular file: no scan can be saved.
    std::fs::write(env.index_dir().join("scans"), b"").unwrap();
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_scan", &json!({"root": root})),
            call(2, "duscope_scans", &json!({})),
        ],
    );
    assert_eq!(served.output.status.code(), Some(0), "{}", served.stderr);
    let result = served.result(1);
    assert_eq!(result["isError"], true, "{result}");
    let envelope = &result["structuredContent"];
    assert_eq!(envelope["ok"], false, "{envelope}");
    assert!(envelope.get("scan").is_none(), "a scan id in {envelope}");
    let error = &envelope["error"];
    assert_eq!(error["code"], "index_write_failed", "{envelope}");
    let message = error["message"].as_str().unwrap();
    assert!(message.starts_with("cannot write the index"), "{message}");
    let hint = error["hint"].as_str().unwrap();
    assert_eq!(result["content"][0]["text"], format!("{message}. {hint}"));
    // The envelope is the error alone: one JSON value, as the verb wrote it.
    assert_eq!(
        serde_json::from_str::<Value>(structured_content(served.line(1))).unwrap(),
        *envelope
    );
    assert_eq!(served.result(2)["structuredContent"]["entries"], json!([]));

    // The command line keeps its behaviour (DEV-75): the envelope it has
    // printed stands, and the failure goes to stderr with exit 1.
    let out = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(printed["ok"], true);
    assert!(printed["scan"]["id"].is_string());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot write the index"), "{stderr}");
    assert!(stderr.contains(hint), "{stderr}");
}

/// A configuration file under the work directory naming `index_dir`.
fn configuration(env: &TestEnv, text: &str) -> PathBuf {
    let file = env.work_dir().join("duscope.toml");
    std::fs::write(&file, text).unwrap();
    file
}

fn config_flag(file: &Path) -> Vec<OsString> {
    vec!["--config".into(), file.as_os_str().to_owned()]
}

/// The `.db` files directly under `dir/scans`.
fn saved_in(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("scans")).map_or(0, |entries| {
        entries
            .filter(|entry| {
                entry
                    .as_ref()
                    .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "db"))
            })
            .count()
    })
}

#[test]
fn p3_mcp_09_a_configuration_that_cannot_be_used_stops_the_server_at_start() {
    let env = TestEnv::new();
    let root = small_tree(&env).join("root");
    for (text, why) in [
        ("[defaults]\nindex_dir = 7\n", "a value of the wrong type"),
        ("[defaults]\nindex_directory = \"x\"\n", "an unknown key"),
    ] {
        let file = configuration(&env, text);
        let served = serve(
            &env,
            &[roots(&[&root]), config_flag(&file)].concat(),
            &[request(1, "tools/list", &json!({}))],
        );
        assert_eq!(
            served.output.status.code(),
            Some(2),
            "{why}: {}",
            served.stderr
        );
        assert!(served.lines.is_empty(), "{why}: {:?}", served.lines);
        assert!(
            served.stderr.contains("duscope.toml"),
            "{why}: {}",
            served.stderr
        );
    }
    // A file --config names that is not there.
    let served = serve(
        &env,
        &[
            roots(&[&root]),
            config_flag(&env.work_dir().join("nowhere.toml")),
        ]
        .concat(),
        &[request(1, "tools/list", &json!({}))],
    );
    assert_eq!(served.output.status.code(), Some(2), "{}", served.stderr);
    assert!(served.lines.is_empty(), "{:?}", served.lines);
}

/// With neither `--index-dir` nor `DUSCOPE_INDEX_DIR`, the server reads and
/// saves in the directory the configuration names, which lies under the
/// test's own work directory. The test environment sets the variable for
/// every command, so this command removes it, as
/// `p2_idx_02_the_index_dir_is_the_flag_then_the_variable_then_the_file` does.
#[test]
fn p3_mcp_09_the_server_reports_and_uses_the_configured_index_directory() {
    let env = TestEnv::new();
    let root = small_tree(&env).join("root");
    let configured = env.work_dir().join("configured");
    let file = configuration(
        &env,
        &format!("[defaults]\nindex_dir = \"{}\"\n", configured.display()),
    );
    // A scan already saved there, which the server must report.
    let out = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json", "--index-dir"])
        .arg(&configured)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let saved: Value = serde_json::from_slice(&out.stdout).unwrap();
    let saved = saved["scan"]["id"].as_str().unwrap().to_owned();
    let mut child = env
        .cmd()
        .arg("mcp")
        .args(roots(&[&root]))
        .args(config_flag(&file))
        .env_remove("DUSCOPE_INDEX_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in [
        call(1, "duscope_scans", &json!({})),
        call(2, "duscope_scan", &json!({"root": root})),
        call(3, "duscope_scans", &json!({})),
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let served = Served {
        lines: String::from_utf8(output.stdout.clone())
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        output,
    };
    assert_eq!(served.output.status.code(), Some(0), "{}", served.stderr);
    assert_eq!(
        listed_ids(&served.result(1)["structuredContent"]),
        [saved.as_str()],
        "{}",
        served.stderr
    );
    let scanned = served.result(2);
    assert_eq!(scanned["isError"], false, "{scanned}");
    let id = scanned["structuredContent"]["scan"]["id"].as_str().unwrap();
    assert_eq!(
        listed_ids(&served.result(3)["structuredContent"]),
        sorted(&[saved.as_str(), id])
    );
    assert_eq!(saved_in(&configured), 2);
    // Neither the variable's directory nor the default was written to.
    assert!(saved_ids(&env).is_empty());
    assert_eq!(saved_in(&env.xdg_cache_home().join("duscope")), 0);
}

/// The configuration's `index_dir` comes after `--index-dir` and
/// `DUSCOPE_INDEX_DIR`.
#[test]
fn p3_mcp_09_the_flag_and_the_variable_come_before_the_configured_index_directory() {
    let env = TestEnv::new();
    let root = small_tree(&env).join("root");
    let configured = env.work_dir().join("configured");
    let file = configuration(
        &env,
        &format!("[defaults]\nindex_dir = \"{}\"\n", configured.display()),
    );
    let scan = [
        call(1, "duscope_scan", &json!({"root": root})),
        call(2, "duscope_scans", &json!({})),
    ];
    // DUSCOPE_INDEX_DIR, which the test environment sets.
    let served = serve(&env, &[roots(&[&root]), config_flag(&file)].concat(), &scan);
    let id = served.result(1)["structuredContent"]["scan"]["id"].clone();
    assert!(id.is_string(), "{}", served.result(1));
    assert_eq!(saved_ids(&env), [id.as_str().unwrap()]);
    assert_eq!(
        served.result(2)["structuredContent"]["entries"][0]["id"],
        id
    );
    assert_eq!(saved_in(&configured), 0);
    // --index-dir, before both.
    let flagged = env.work_dir().join("flagged");
    let served = serve(
        &env,
        &[
            roots(&[&root]),
            config_flag(&file),
            vec!["--index-dir".into(), flagged.clone().into()],
        ]
        .concat(),
        &scan,
    );
    let listed = &served.result(2)["structuredContent"]["entries"];
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(
        listed[0]["id"],
        served.result(1)["structuredContent"]["scan"]["id"]
    );
    assert_eq!(saved_in(&flagged), 1);
    assert_eq!(saved_in(&configured), 0);
    assert_eq!(saved_ids(&env).len(), 1);
}

/// P3-MCP-10: a `partial_read` warning's hint offers `--strict`, and the
/// list tools take it as `strict`: the call then fails as the verb does,
/// its envelope `top --strict --json`'s.
#[test]
fn p3_mcp_10_strict_fails_a_list_tool_over_a_partial_scan() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new();
    if !env.fixtures().unreadable_effective() {
        eprintln!("skipped: running as root, a mode-000 directory is readable");
        return;
    }
    let base = small_tree(&env);
    let root = base.join("root");
    let closed = root.join("closed");
    std::fs::create_dir_all(closed.join("inside")).unwrap();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
    let saved = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_top", &json!({})),
            call(2, "duscope_top", &json!({"strict": true})),
        ],
    );
    let lenient = served.result(1);
    assert_ne!(lenient["isError"], true, "{lenient}");
    let warning = lenient["structuredContent"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "partial_read")
        .unwrap_or_else(|| panic!("no partial_read: {lenient}"));
    assert!(
        warning["hint"].as_str().unwrap().contains("--strict"),
        "{warning}"
    );
    let strict = served.result(2);
    assert_eq!(strict["isError"], true, "{strict}");
    assert_eq!(
        strict["structuredContent"]["error"]["code"],
        "permission_denied"
    );
    assert_eq!(
        structured_content(served.line(2)),
        cli_json(&env, &args(&[&"top", &"--no-scan", &"--strict", &root]))
    );
}

// P5-MCP-02.

/// `rows` rows of one `value`, an SQL expression.
fn repeated(value: &str, rows: u32) -> String {
    format!(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {rows}) \
         SELECT {value} AS v FROM c"
    )
}

/// A result's length as a client counts it: its JSON's UTF-16 code units.
fn units(result: &Value) -> usize {
    serde_json::to_string(result)
        .unwrap()
        .encode_utf16()
        .count()
}

/// Every reply stays within the `maxResultSizeChars` each tool declares, at
/// the default and below it: five values of 1 MB, which spill with the
/// first row cut short; two rows of control characters, 12 MB as JSON; an
/// error quoting a 200,000-character `scan_id`, cut; a JSON Schema of 18 KB,
/// an object no list spills from a shell; a hundred rows; a summary.
#[test]
fn p5_mcp_02_every_reply_stays_within_max_result_size_chars() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let five = repeated("printf('%.*c', 999999, 'x')", 5);
    let control = repeated("printf('%.*c', 999999, CAST(x'01' AS TEXT))", 2);
    for max in [24_000_usize, 5_000] {
        let args = [
            roots(&[&home]),
            vec!["--max-chars".into(), max.to_string().into()],
        ]
        .concat();
        let served = serve(
            &env,
            &args,
            &[
                request(1, "tools/list", &json!({})),
                call(2, "duscope_query", &json!({"path": home, "sql": five})),
                call(3, "duscope_query", &json!({"path": home, "sql": control})),
                call(4, "duscope_top", &json!({"scan_id": "z".repeat(200_000)})),
                call(5, "duscope_schema", &json!({"envelope": "explain"})),
                call(
                    6,
                    "duscope_top",
                    &json!({"path": home, "files": true, "limit": 100}),
                ),
                call(7, "duscope_summary", &json!({"path": home})),
            ],
        );
        for tool in served.result(1)["tools"].as_array().unwrap() {
            assert_eq!(tool["_meta"]["anthropic/maxResultSizeChars"], max);
        }
        for id in 2..=7 {
            let result = served.result(id);
            let length = units(&result);
            assert!(length <= max, "{max}: call {id}: {length}");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.encode_utf16().count() <= 600, "{text}");
        }
        let stub = &served.result(2)["structuredContent"];
        assert_eq!(stub["spilled"]["rows"], 5, "{stub}");
        assert_eq!(stub["preview_truncated"], true);
        let value = stub["preview"][0][0].as_str().unwrap();
        assert!(!value.is_empty() && value.bytes().all(|b| b == b'x'));
        assert!(served.result(3)["structuredContent"]["spilled"].is_object());
        let error = served.result(4);
        assert_eq!(error["isError"], true);
        assert_eq!(error["structuredContent"]["error"]["code"], "refused_path");
        assert!(
            error["structuredContent"]["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("scan_id zzz")
        );
        // The schema is whole where it fits, in a file where it does not.
        let schema = &served.result(5)["structuredContent"];
        assert_eq!(schema.get("spilled").is_some(), max < 20_000, "{max}");
        // An object spilled has no rows to count.
        let text = served.result(5)["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(text.contains("the envelope is in "), max < 20_000, "{text}");
        assert!(!text.contains("0 rows"), "{text}");
    }
    // --max-chars 0 spills nothing, and declares no size.
    let served = serve(
        &env,
        &[roots(&[&home]), vec!["--max-chars".into(), "0".into()]].concat(),
        &[request(1, "tools/list", &json!({}))],
    );
    for tool in served.result(1)["tools"].as_array().unwrap() {
        assert!(tool["_meta"].get("anthropic/maxResultSizeChars").is_none());
    }
}

/// The result of `request` (id 1) to `duscope mcp ARGS`, whose input stays
/// open until the reply comes: a client gone stops a delete's plan.
fn answered(env: &TestEnv, args: &[OsString], request: &Value) -> Value {
    let mut child = env
        .cmd()
        .arg("mcp")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{request}").unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let reply = loop {
        let mut line = String::new();
        assert!(stdout.read_line(&mut line).unwrap() > 0, "no reply");
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["id"] == 1 {
            break message;
        }
    };
    drop(stdin);
    child.wait().unwrap();
    reply["result"].clone()
}

/// A `duscope_delete` dry run that fails (six items, each off its figure)
/// keeps `ok: false`, its error's code and message, and is never spilled:
/// whole within `--max-chars`, and past it, its plan's last items left out
/// until it fits, the items it keeps whole and in the order given, which the
/// text block says.
#[test]
fn p5_mcp_02_a_failed_delete_past_the_budget_keeps_its_error() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let dir = base
        .join("root")
        .join("d".repeat(200))
        .join("e".repeat(200));
    std::fs::create_dir_all(&dir).unwrap();
    let files: Vec<PathBuf> = (0..6).map(|n| dir.join(format!("{n}.bin"))).collect();
    for file in &files {
        std::fs::write(file, vec![0u8; 5_000]).unwrap();
    }
    save(&env, &base.join("root"));
    let items: Vec<Value> = files
        .iter()
        .map(|file| {
            let facts: Value = serde_json::from_str(&cli_json(
                &env,
                &["explain".into(), file.as_os_str().to_owned()],
            ))
            .unwrap();
            json!({
                "path": facts["query"]["path"],
                "handle": facts["result"]["handle"],
                "expect_bytes": 1,
            })
        })
        .collect();
    let paths: Vec<String> = files
        .iter()
        .map(|file| file.to_str().unwrap().to_owned())
        .collect();
    for (max, kept) in [(24_000_usize, Some(6)), (6_000, None), (3_000, None)] {
        let args = [
            roots(&[&base]),
            vec![
                "--allow-delete".into(),
                "--max-chars".into(),
                max.to_string().into(),
            ],
        ]
        .concat();
        let result = answered(
            &env,
            &args,
            &call(1, "duscope_delete", &json!({"items": items})),
        );
        assert_eq!(result["isError"], true, "{max}");
        let length = units(&result);
        assert!(length <= max, "{max}: {length}");
        let envelope = &result["structuredContent"];
        assert!(envelope.get("spilled").is_none(), "{max}: {envelope}");
        assert_eq!(envelope["ok"], false, "{max}");
        assert_eq!(envelope["error"]["code"], "expectation_mismatch", "{max}");
        let message = envelope["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("6 of the 6 items"), "{max}: {message}");
        assert_eq!(envelope["query"]["handle_count"], 6, "{max}");
        // The items it keeps are the first, whole, and their paths too.
        let listed = envelope["result"]["plan"]["items"].as_array().unwrap();
        let named = envelope["query"]["paths"].as_array().unwrap();
        assert_eq!(listed.len(), named.len(), "{max}");
        for (at, item) in listed.iter().enumerate() {
            assert_eq!(item["path"], paths[at].as_str(), "{max}");
            assert_eq!(named[at], paths[at].as_str(), "{max}");
            assert_eq!(item["reason"], "expectation_mismatch", "{max}");
        }
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("6 of the 6 items"), "{max}: {text}");
        assert!(text.encode_utf16().count() <= 600, "{text}");
        if let Some(n) = kept {
            assert_eq!(listed.len(), n, "{max}");
            assert!(!text.contains("leaves out"), "{text}");
        } else {
            assert!(listed.len() < 6, "{max}");
            let note = format!(
                "leaves out the plan's last {} of its 6 items",
                6 - listed.len()
            );
            assert!(text.contains(&note), "{max}: {text}");
        }
        let out = env.index_dir().join("out");
        let spilled = std::fs::read_dir(&out).map_or(0, |dir| {
            dir.filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().contains("-clean-")
            })
            .count()
        });
        assert_eq!(spilled, 0, "{max}");
    }
    assert!(files.iter().all(|file| file.exists()));
}

/// A `duscope_delete` whose items free other than the client said names
/// each of them by its place in `items`, the first ten and how many more:
/// in the error's message and in the text block, whose 600 characters one
/// item's path alone can fill.
#[test]
fn p5_core_28b_every_item_off_its_figure_is_named_by_its_place() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let dir = base.join(format!("root/{}/{}", "d".repeat(200), "e".repeat(200)));
    std::fs::create_dir_all(&dir).unwrap();
    for n in 0..13 {
        std::fs::write(dir.join(format!("{n:02}.bin")), vec![0u8; 5_000]).unwrap();
    }
    save(&env, &base.join("root"));
    // A folder made since the scan, which no figure from it is held to.
    let since = dir.join("since");
    std::fs::create_dir(&since).unwrap();
    std::fs::write(since.join("new.bin"), vec![0u8; 5_000]).unwrap();
    let item = |name: &str, right: bool| {
        let path = dir.join(name);
        let facts: Value = serde_json::from_str(&cli_json(
            &env,
            &["explain".into(), path.as_os_str().to_owned()],
        ))
        .unwrap();
        let frees = facts["result"]["freeable_now_bytes"].as_u64();
        json!({
            "path": facts["query"]["path"],
            "handle": facts["result"]["handle"],
            "expect_bytes": if right { frees.unwrap() } else { 1 },
        })
    };
    let args = [
        roots(&[&base]),
        vec!["--allow-delete".into(), "--max-chars".into(), "0".into()],
    ]
    .concat();
    let refused = |items: &[Value], dry: bool| {
        let arguments = json!({"items": items, "dry_run": dry});
        let result = answered(&env, &args, &call(1, "duscope_delete", &arguments));
        assert_eq!(result["isError"], true, "{result}");
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["code"], "expectation_mismatch", "{result}");
        let message = error["message"].as_str().unwrap().to_owned();
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        assert!(text.encode_utf16().count() <= 600, "{text}");
        [message, text]
    };
    let name = |n: usize| format!("{n:02}.bin");
    // Two of four, the one between them as it was said to be.
    let two = [
        item(&name(0), true),
        item(&name(1), false),
        item(&name(2), true),
        item(&name(3), false),
    ];
    for dry in [true, false] {
        for said in refused(&two, dry) {
            assert!(
                said.starts_with(
                    "2 of the 4 items free other than they were expected to, so nothing was \
                     moved: items[1] and items[3]; the first: "
                ),
                "{said}"
            );
        }
    }
    let [message, _] = refused(&two, true);
    let first = dir.join(name(1));
    assert!(
        message.contains(&format!("{} frees ", first.display()))
            && message.ends_with("bytes, not within 1% of 1"),
        "{message}"
    );
    // One alone, and one whose bytes the scan does not hold.
    for (items, says) in [
        (vec![item(&name(0), true), item(&name(1), false)], "frees "),
        (
            vec![item(&name(0), true), item("since", false)],
            "the saved scan does not hold everything under ",
        ),
    ] {
        let [message, text] = refused(&items, true);
        for said in [&message, &text] {
            assert!(
                said.starts_with(
                    "1 of the 2 items free other than they were expected to, so nothing was \
                     moved: items[1]: "
                ),
                "{said}"
            );
        }
        assert!(message.contains(says), "{message}");
    }
    // Thirteen: the first ten, and how many more, then the first one's
    // figures; the text ends with what to do, too.
    let many: Vec<Value> = (0..13).map(|n| item(&name(n), false)).collect();
    for said in refused(&many, true) {
        assert!(said.starts_with("13 of the 13 items"), "{said}");
        for at in 0..10 {
            assert!(said.contains(&format!("items[{at}]")), "{at}: {said}");
        }
        assert!(!said.contains("items[10]"), "{said}");
        assert!(said.contains(" and 3 more; the first: "), "{said}");
        assert!(said.contains(" bytes, not within 1% of 1"), "{said}");
    }
    let [_, text] = refused(&many, true);
    assert!(
        text.ends_with("Review the plan's frees_bytes for each item and pass them as expect_bytes"),
        "{text}"
    );
    for n in 0..13 {
        assert!(dir.join(name(n)).exists(), "nothing moved");
    }
    assert!(since.exists());
}

/// A `duscope_delete` that moves some of its 60 items and fails the rest
/// (those in a folder it cannot write; on macOS the test environment's
/// Trash refuses them all) keeps, past the default `--max-chars`, `ok:
/// false`, its error, the count it moved, and the first items' outcomes;
/// the text says the last are left out.
#[test]
fn p5_mcp_02_a_failed_move_past_the_budget_keeps_its_count_and_error() {
    use std::os::unix::fs::PermissionsExt;
    let env = TestEnv::new();
    let uid = env.command("id").arg("-u").output().unwrap();
    if String::from_utf8_lossy(&uid.stdout).trim() == "0" {
        // No mode stops root.
        return;
    }
    let base = env.work_dir().canonicalize().unwrap();
    let long = "p".repeat(100);
    let (open, shut) = (
        base.join("root/open").join(&long),
        base.join("root/shut").join(&long),
    );
    let mut files = Vec::new();
    for dir in [&open, &shut] {
        std::fs::create_dir_all(dir).unwrap();
        for n in 0..30 {
            let file = dir.join(format!("object_{n:02}.o"));
            std::fs::write(&file, vec![1u8; 5_000]).unwrap();
            files.push(file);
        }
    }
    save(&env, &base.join("root"));
    let items: Vec<Value> = files
        .iter()
        .map(|file| {
            let facts: Value = serde_json::from_str(&cli_json(
                &env,
                &["explain".into(), file.as_os_str().to_owned()],
            ))
            .unwrap();
            json!({
                "path": facts["query"]["path"],
                "handle": facts["result"]["handle"],
                "expect_bytes": facts["result"]["freeable_now_bytes"],
            })
        })
        .collect();
    let mode = |dir: &Path, mode: u32| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(&shut, 0o555);
    let args = [roots(&[&base]), vec!["--allow-delete".into()]].concat();
    let result = answered(
        &env,
        &args,
        &call(
            1,
            "duscope_delete",
            &json!({"items": items, "dry_run": false}),
        ),
    );
    mode(&shut, 0o755);
    let moved = files.iter().filter(|file| !file.exists()).count();
    assert!(moved <= 30, "{moved}");
    // On macOS nothing may leave the tree: its items lie on the startup
    // volume, whose Trash is the account's own, and the test environment
    // keeps every move out of it.
    if std::env::consts::OS == "macos" {
        assert_eq!(moved, 0, "an item of the startup volume left the tree");
    }
    assert_eq!(result["isError"], true);
    let length = units(&result);
    assert!(length <= 24_000, "{length}");
    let envelope = &result["structuredContent"];
    assert!(envelope.get("spilled").is_none(), "{envelope}");
    assert_eq!(envelope["ok"], false);
    assert!(envelope["error"]["code"].is_string(), "{envelope}");
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(message.contains("60 items"), "{message}");
    assert_eq!(envelope["result"]["trashed_count"], moved);
    let listed = envelope["result"]["plan"]["items"].as_array().unwrap();
    assert!(!listed.is_empty() && listed.len() < 60, "{}", listed.len());
    for (at, item) in listed.iter().enumerate() {
        assert_eq!(item["path"], files[at].to_str().unwrap());
        let outcome = if files[at].exists() {
            "failed"
        } else {
            "trashed"
        };
        assert_eq!(item["outcome"], outcome, "{item}");
    }
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("60 items"), "{text}");
    let note = format!(
        "leaves out the plan's last {} of its 60 items",
        60 - listed.len()
    );
    assert!(text.contains(&note), "{text}");
}

/// The files of the index directory's folder `name`, by name, with their
/// lengths.
fn listed(env: &TestEnv, name: &str) -> Vec<(String, u64)> {
    let mut files: Vec<(String, u64)> = std::fs::read_dir(env.index_dir().join(name))
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, entry.metadata().unwrap().len())
        })
        .collect();
    files.sort();
    files
}

/// A server that makes 50 spills and saves 12 scans keeps the newest 16
/// spills (64 MiB at most) and 8 scans of its own, each scan with its mark
/// in the index directory's `mcp`, and removes a mark whose scan is gone;
/// the scan and the spill a person made from the command line in the same
/// index directory stay.
#[test]
fn p5_mcp_02_a_server_bounds_what_its_calls_leave() {
    let env = TestEnv::new();
    let (home, person) = saved_home(&env);
    let base = small_tree(&env);
    let root = base.join("root");
    let wide = "SELECT printf('%.*c', 30000, 'x') AS v";
    let out = env
        .cmd()
        .arg("query")
        .arg(&home)
        .args(["--sql", wide, "--json"])
        .output()
        .unwrap();
    let stub: Value = serde_json::from_slice(&out.stdout).unwrap();
    let own = PathBuf::from(stub["spilled"]["path"].as_str().unwrap());
    let gone = env.index_dir().join("mcp/0123456789ab");
    std::fs::create_dir_all(gone.parent().unwrap()).unwrap();
    std::fs::write(&gone, b"").unwrap();
    let mut requests = Vec::new();
    for id in 1..=50 {
        requests.push(call(
            id,
            "duscope_query",
            &json!({"path": home, "sql": wide}),
        ));
    }
    for id in 51..=62 {
        requests.push(call(id, "duscope_scan", &json!({"root": root})));
    }
    let served = serve(&env, &roots(&[&home, &root]), &requests);
    let mut newest = String::new();
    for id in 1..=62 {
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{id}: {result}");
        if id <= 50 {
            assert!(result["structuredContent"]["spilled"].is_object(), "{id}");
        } else {
            newest = result["structuredContent"]["scan"]["id"]
                .as_str()
                .unwrap()
                .to_owned();
        }
    }
    let spills: Vec<(String, u64)> = listed(&env, "out")
        .into_iter()
        .filter(|(name, _)| name.contains("-mcp-query-"))
        .collect();
    assert!((1..=16).contains(&spills.len()), "{spills:?}");
    assert!(spills.iter().map(|(_, bytes)| bytes).sum::<u64>() <= 64 << 20);
    assert!(own.exists(), "the person's spill");
    let scans = listed(&env, "scans");
    let names: Vec<&str> = scans.iter().map(|(name, _)| name.as_str()).collect();
    let marks: Vec<String> = listed(&env, "mcp").into_iter().map(|(id, _)| id).collect();
    assert!(
        names.contains(&format!("{person}.db").as_str()),
        "{names:?}"
    );
    assert!(!marks.contains(&person), "{marks:?}");
    assert!(!gone.exists());
    assert_eq!(marks.len(), 8, "{marks:?}");
    for id in &marks {
        assert!(names.contains(&format!("{id}.db").as_str()), "{id}");
    }
    assert!(marks.contains(&newest), "{newest}: {marks:?}");
    // The person's scan and the server's 8: nothing else is saved.
    assert_eq!(names.len(), 9, "{names:?}");
    // The marks' folder is the owner's alone, as `scans` and `out` are.
    let mode = std::fs::metadata(env.index_dir().join("mcp"))
        .unwrap()
        .mode();
    assert_eq!(mode & 0o7777, 0o700);
}

#[test]
fn p5_mcp_06_a_max_chars_past_what_claude_code_takes_is_declared_as_that() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let served = serve(
        &env,
        &[
            roots(&[&base.join("root")]),
            vec!["--max-chars".into(), "1000000".into()],
        ]
        .concat(),
        &[request(1, "tools/list", &json!({}))],
    );
    for tool in served.result(1)["tools"].as_array().unwrap() {
        assert_eq!(
            tool["_meta"]["anthropic/maxResultSizeChars"], 500_000,
            "{tool}"
        );
    }
    // The person who started the server is told.
    assert!(
        served.stderr.contains("--max-chars 1000000") && served.stderr.contains("500000"),
        "{}",
        served.stderr
    );
}

// P5-MCP-05: with no `scan_id`, or `latest`, every tool reads the same saved
// scan: the newest the roots show that holds the path, whatever options it
// was taken with (an import aside), and not one that listed the path and
// left it out.

/// A root of its own, canonical, holding `keep/file` and `big/file`, saved
/// twice: first as a scan would take it by default, then, newer, with
/// `--exclude big`, which lists `big` and does not enter it. The root and
/// the two ids, older first.
fn two_scans(env: &TestEnv) -> (PathBuf, String, String) {
    let root = env.work_dir().canonicalize().unwrap().join("two");
    for dir in ["keep", "big"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("file"), vec![0u8; 20_000]).unwrap();
    }
    let older = save_with(env, &root, &["--test-now", "2036-12-30T00:00:00Z"]);
    let newer = save_with(
        env,
        &root,
        &["--exclude", "big", "--test-now", "2036-12-31T00:00:00Z"],
    );
    (root, older, newer)
}

/// What `tool`, given `arguments` and a `path`, reads with no `scan_id` and
/// with `latest`: at the root, which both scans hold, the newer, taken with
/// other options than the tool's verb would scan with; at `big`, which the
/// newer one listed and left out, the older.
fn every_tool_reads_the_same_scan(tool: &str, arguments: &Value) {
    let env = TestEnv::new();
    let (root, older, newer) = two_scans(&env);
    let with = |path: &Path, latest: bool| {
        let mut arguments = arguments.clone();
        arguments["path"] = json!(path);
        if latest {
            arguments["scan_id"] = json!("latest");
        }
        arguments
    };
    let big = root.join("big");
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, tool, &with(&root, false)),
            call(2, tool, &with(&root, true)),
            call(3, tool, &with(&big, false)),
            call(4, tool, &with(&big, true)),
        ],
    );
    for (id, expected) in [(1, &newer), (2, &newer), (3, &older), (4, &older)] {
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{tool} {id}: {result}");
        assert_eq!(
            result["structuredContent"]["scan"]["id"],
            expected.as_str(),
            "{tool} {id}: {result}"
        );
    }
}

#[test]
fn p5_mcp_05_duscope_summary_reads_the_scan_every_tool_reads() {
    every_tool_reads_the_same_scan("duscope_summary", &json!({}));
}

#[test]
fn p5_mcp_05_duscope_top_reads_the_scan_every_tool_reads() {
    every_tool_reads_the_same_scan("duscope_top", &json!({"files": true}));
}

#[test]
fn p5_mcp_05_duscope_by_type_reads_the_scan_every_tool_reads() {
    every_tool_reads_the_same_scan("duscope_by_type", &json!({}));
}

#[test]
fn p5_mcp_05_duscope_caches_reads_the_scan_every_tool_reads() {
    every_tool_reads_the_same_scan("duscope_caches", &json!({}));
}

#[test]
fn p5_mcp_05_duscope_stale_reads_the_scan_every_tool_reads() {
    every_tool_reads_the_same_scan("duscope_stale", &json!({}));
}

#[test]
fn p5_mcp_05_duscope_explain_reads_the_scan_every_tool_reads() {
    every_tool_reads_the_same_scan("duscope_explain", &json!({}));
}

#[test]
fn p5_mcp_05_duscope_query_reads_the_scan_every_tool_reads() {
    every_tool_reads_the_same_scan("duscope_query", &json!({"sql": "SELECT 1 AS one"}));
}

#[test]
fn p5_mcp_05_duscope_schema_reads_the_scan_every_tool_reads() {
    every_tool_reads_the_same_scan("duscope_schema", &json!({}));
}

/// A call that asks for access times reads the newest scan that holds them,
/// one taken with `--attrs full`, though a newer scan of the root was taken
/// without: the one scan every tool reads otherwise holds none.
#[test]
fn p5_mcp_05_duscope_stale_with_atime_reads_the_newest_scan_with_access_times() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let full = save_with(
        &env,
        &root,
        &["--attrs", "full", "--test-now", "2036-12-30T00:00:00Z"],
    );
    let basic = save_with(&env, &root, &["--test-now", "2036-12-31T00:00:00Z"]);
    let atime = json!({"path": root, "atime": true, "older_than": "1h", "min_size": "1"});
    let mut latest = atime.clone();
    latest["scan_id"] = json!("latest");
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_stale", &atime),
            call(2, "duscope_stale", &latest),
            call(3, "duscope_stale", &json!({"path": root})),
        ],
    );
    for (id, expected) in [(1, &full), (2, &full), (3, &basic)] {
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{id}: {result}");
        assert_eq!(
            result["structuredContent"]["scan"]["id"],
            expected.as_str(),
            "{id}: {result}"
        );
    }
}

/// A tool call that asks for what only a scan taken with `--attrs full`
/// holds, of a scan without it, is told in the tools' words how to get one,
/// whether it named the scan or the server chose it, and that works.
#[test]
fn p5_core_24a_a_tools_full_attributes_hint_names_the_tools() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let basic = save(&env, &root);
    let stale = json!({"path": root, "atime": true, "older_than": "1h", "min_size": "1"});
    let fields = json!({"path": root, "fields": ["path", "atime"]});
    let of = |arguments: &Value, id: &str| {
        let mut arguments = arguments.clone();
        arguments["scan_id"] = json!(id);
        arguments
    };
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_stale", &of(&stale, &basic)),
            call(2, "duscope_stale", &fields),
            call(3, "duscope_scan", &json!({"root": root, "attrs": "full"})),
        ],
    );
    for id in [1, 2] {
        let result = served.result(id);
        assert_eq!(result["isError"], true, "{id}: {result}");
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["code"], "attrs_not_collected", "{error}");
        assert_eq!(
            error["hint"],
            "Call duscope_scan with attrs full, then call duscope_stale again with that scan's \
             id as scan_id"
        );
    }
    let scanned = served.result(3);
    let full = scanned["structuredContent"]["scan"]["id"].as_str().unwrap();
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_stale", &of(&stale, full)),
            call(2, "duscope_stale", &of(&fields, full)),
        ],
    );
    for id in [1, 2] {
        let result = served.result(id);
        assert_eq!(result["isError"], false, "{id}: {result}");
        assert_eq!(result["structuredContent"]["scan"]["id"], full, "{result}");
    }
}

/// `duscope_scan` with `max_age` hands back a saved scan, which then counts
/// as the newest the server handed out: the trim after the next save keeps
/// it, where it had kept the eight saved last.
#[test]
fn p5_mcp_05_a_scan_max_age_hands_back_survives_the_next_save() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap().join("dirs");
    let dirs: Vec<PathBuf> = (0..=8).map(|n| base.join(format!("d{n}"))).collect();
    for dir in &dirs {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("file"), b"x").unwrap();
    }
    let mut calls: Vec<Value> = (1..=8)
        .zip(&dirs)
        .map(|(n, dir)| call(n, "duscope_scan", &json!({"root": dir})))
        .collect();
    calls.push(call(
        9,
        "duscope_scan",
        &json!({"root": dirs[0], "max_age": "1h"}),
    ));
    calls.push(call(10, "duscope_scan", &json!({"root": dirs[8]})));
    let served = serve(&env, &roots(&[&base]), &calls);
    let id = |n: u64| {
        let result = served.result(n);
        assert_eq!(result["isError"], false, "{n}: {result}");
        result["structuredContent"]["scan"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = id(1);
    assert_eq!(id(9), first, "max_age handed back the first scan");
    let kept = saved_ids(&env);
    assert_eq!(kept.len(), 8, "{kept:?}");
    assert!(
        kept.contains(&first),
        "the scan handed back is kept: {kept:?}"
    );
    assert!(
        !kept.contains(&id(2)),
        "the oldest handed out goes: {kept:?}"
    );
}

/// A miss through a tool counts no saved scan of an older index version:
/// such a scan says nothing of its root, so the roots cannot place it, and
/// the count would tell a client of scans outside them. From a shell the
/// miss says how many the index directory holds.
#[test]
fn p5_mcp_05_a_tool_s_miss_counts_no_saved_scan_the_roots_cannot_place() {
    let env = TestEnv::new();
    let base = small_tree(&env);
    let root = base.join("root");
    let scans = env.index_dir().join("scans");
    std::fs::create_dir_all(&scans).unwrap();
    let older = scans.join("f17ed0000200.db");
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/duscope-core/tests/fixtures/index");
    std::fs::copy(fixtures.join("v2.0.db"), &older).unwrap();
    std::fs::set_permissions(&older, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let shell: Value =
        serde_json::from_str(&cli_json(&env, &args(&[&"summary", &root, &"--no-scan"]))).unwrap();
    let message = shell["error"]["message"].as_str().unwrap();
    assert!(
        message.ends_with(
            " (the index directory holds 1 saved scan of an older index version, which this \
             duscope cannot read)"
        ),
        "{message}"
    );
    let served = serve(
        &env,
        &roots(&[&root]),
        &[
            call(1, "duscope_summary", &json!({"path": root})),
            call(2, "duscope_top", &json!({"path": root})),
        ],
    );
    for id in 1..=2 {
        let error = &served.result(id)["structuredContent"]["error"];
        assert_eq!(error["code"], "scan_not_found", "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(!message.contains("older index version"), "{message}");
    }
}
