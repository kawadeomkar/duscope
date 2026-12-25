//! P5-CORE-29: JSON and ndjson, from every writer, write DEL and the C1
//! control characters (U+007F to U+009F) as `\u` escapes (`\u009b`), the
//! same characters to a reader: the envelope and its `ndjson` lines,
//! `export`'s ncdu and `ndjson` files, and the MCP server's results. Every
//! count of what they write counts the escapes as written: whether an
//! envelope fits `--max-chars`, the preview of one that does not, and
//! `query`'s 16 MiB.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

/// A name holding DEL, U+009B (C1's CSI), U+0080 and U+009F, each beside a
/// character JSON escapes itself (a quote, a newline), so at the ends of
/// the writer's runs of plain text.
const NAME: &[u8] = b"e-\x7f\"\xc2\x9b2J\n\xc2\x80\x7f\xc2\x9f-end";

/// `NAME` inside a JSON string, as every writer writes it.
const ESCAPED: &str = r#"e-\u007f\"\u009b2J\n\u0080\u007f\u009f-end"#;

/// `NAME` as text.
fn name() -> &'static str {
    std::str::from_utf8(NAME).unwrap()
}

/// Whether `bytes` hold DEL or a C1 character as it is.
fn holds_del_or_c1(bytes: &[u8]) -> bool {
    bytes.contains(&0x7f)
        || bytes
            .windows(2)
            .any(|w| w[0] == 0xc2 && (0x80..=0x9f).contains(&w[1]))
}

/// `bytes`, JSON, `ndjson` or ncdu's file, checked to hold DEL and C1 only
/// as escapes, and to hold `escaped`; each value read back.
fn written(bytes: &[u8], escaped: &str, which: &str) -> Vec<Value> {
    let text = String::from_utf8(bytes.to_vec()).unwrap_or_else(|e| panic!("{which}: {e}"));
    assert!(!holds_del_or_c1(bytes), "{which}: {text}");
    assert!(text.contains(escaped), "{which}: {text}");
    serde_json::Deserializer::from_str(&text)
        .into_iter::<Value>()
        .map(|value| value.unwrap_or_else(|e| panic!("{which}: {e}: {text}")))
        .collect()
}

/// Every string in `value`, keys among them.
fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
        Value::Object(map) => {
            for (key, item) in map {
                out.push(key.clone());
                strings(item, out);
            }
        }
        _ => {}
    }
}

/// Whether a string of `values` holds `NAME`.
fn names(values: &[Value]) -> bool {
    let mut all = Vec::new();
    for value in values {
        strings(value, &mut all);
    }
    all.iter().any(|text| text.contains(name()))
}

fn run(env: &TestEnv, args: &[&OsStr]) -> Output {
    let out = env.cmd().args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// `root/NAME/f`, `root` canonical, scanned and saved: `root` and the
/// scan's id.
fn saved(env: &TestEnv) -> (PathBuf, String) {
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    let dir = root.join(OsStr::from_bytes(NAME));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("f"), "x").unwrap();
    let out = run(
        env,
        &[
            "scan".as_ref(),
            root.as_os_str(),
            "--save".as_ref(),
            "--json".as_ref(),
        ],
    );
    let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = envelope["scan"]["id"].as_str().unwrap().to_owned();
    (root, id)
}

/// `query PATH --sql SQL ARGS`, its output whatever it is.
fn query(env: &TestEnv, root: &Path, sql: &str, args: &[&str]) -> Output {
    env.cmd()
        .arg("query")
        .arg(root)
        .args(["--sql", sql])
        .args(args)
        .output()
        .unwrap()
}

/// A value of DEL, a quote, U+009B, a newline, U+0080 and U+009F.
const VALUE_SQL: &str = "SELECT CAST(x'7f22c29b0ac280c29f' AS TEXT) AS v";

/// That value inside a JSON string.
const VALUE_ESCAPED: &str = r#""\u007f\"\u009b\n\u0080\u009f""#;

#[test]
fn p5_core_29_names_in_json_and_ndjson_are_written_with_u_escapes() {
    let env = TestEnv::new();
    let (root, _) = saved(&env);
    let dir = root.join(OsStr::from_bytes(NAME));
    let file = dir.join("f");
    let cases: [Vec<&OsStr>; 6] = [
        vec!["top".as_ref(), root.as_os_str(), "--json".as_ref()],
        vec![
            "top".as_ref(),
            root.as_os_str(),
            "--files".as_ref(),
            "--json".as_ref(),
        ],
        vec![
            "top".as_ref(),
            root.as_os_str(),
            "--files".as_ref(),
            "--format".as_ref(),
            "ndjson".as_ref(),
        ],
        vec!["tree".as_ref(), root.as_os_str(), "--json".as_ref()],
        vec!["explain".as_ref(), dir.as_os_str(), "--json".as_ref()],
        vec!["explain".as_ref(), file.as_os_str(), "--json".as_ref()],
    ];
    for args in cases {
        let out = run(&env, &args);
        let which = format!("{args:?}");
        let values = written(&out.stdout, ESCAPED, &which);
        assert!(names(&values), "{which}");
    }
    // And a query's values, in both formats.
    for format in [&["--json"][..], &["--format", "ndjson"]] {
        let out = query(&env, &root, VALUE_SQL, format);
        assert!(out.status.success(), "{format:?}");
        let values = written(&out.stdout, VALUE_ESCAPED, &format!("query {format:?}"));
        let mut all = Vec::new();
        for value in &values {
            strings(value, &mut all);
        }
        assert!(all.iter().any(|v| v == "\u{7f}\"\u{9b}\n\u{80}\u{9f}"));
    }
}

#[test]
fn p5_core_29_exports_write_del_and_c1_as_u_escapes_and_read_back() {
    let env = TestEnv::new();
    let (_, id) = saved(&env);
    let export = |format: &str| {
        run(
            &env,
            &[
                "export".as_ref(),
                "--scan".as_ref(),
                id.as_ref(),
                "--format".as_ref(),
                format.as_ref(),
            ],
        )
        .stdout
    };
    let ndjson = export("ndjson");
    assert!(names(&written(&ndjson, ESCAPED, "export ndjson")));
    let ncdu = export("ncdu");
    assert!(names(&written(&ncdu, ESCAPED, "export ncdu")));
    // ncdu's file imports back to the same name.
    let file = env.work_dir().join("export.json");
    fs::write(&file, &ncdu).unwrap();
    let imported = run(
        &env,
        &[
            "import".as_ref(),
            file.as_os_str(),
            "--json".as_ref(),
            "--max-chars".as_ref(),
            "0".as_ref(),
        ],
    );
    let imported: Value = serde_json::from_slice(&imported.stdout).unwrap();
    let imported = imported["scan"]["id"].as_str().unwrap();
    let top = run(
        &env,
        &[
            "top".as_ref(),
            "--scan".as_ref(),
            imported.as_ref(),
            "--files".as_ref(),
            "--json".as_ref(),
            "--max-chars".as_ref(),
            "0".as_ref(),
        ],
    );
    assert!(names(&written(&top.stdout, ESCAPED, "top of the import")));
}

/// `agent --skill --json` names the files it wrote, whose paths come from
/// `--dir` (or the working directory), so from a tree: under a folder
/// named with DEL and C1, its answer holds them as escapes.
#[test]
fn p5_core_29_agent_skill_names_the_files_it_wrote_with_u_escapes() {
    let env = TestEnv::new();
    let dir = fs::canonicalize(env.work_dir())
        .unwrap()
        .join(OsStr::from_bytes(NAME));
    fs::create_dir_all(&dir).unwrap();
    let out = run(
        &env,
        &[
            "agent".as_ref(),
            "--skill".as_ref(),
            "--dir".as_ref(),
            dir.as_os_str(),
            "--json".as_ref(),
        ],
    );
    let values = written(&out.stdout, ESCAPED, "agent --skill --json");
    assert!(names(&values), "{}", values[0]);
    let paths = values[0]["written"].as_array().unwrap();
    assert!(!paths.is_empty(), "{}", values[0]);
    for path in paths {
        let path = path.as_str().unwrap();
        assert!(path.starts_with(dir.to_str().unwrap()), "{path}");
    }
}

/// An envelope of `n` U+009B is written whole within `--max-chars` of its
/// characters as written, escapes counted at six, and spilled one under:
/// the count that decides is what is written.
#[test]
fn p5_core_29_max_chars_counts_an_envelope_as_written() {
    let env = TestEnv::new();
    let (root, _) = saved(&env);
    let sql = "SELECT replace(printf('%.*c', 200, 'x'), 'x', CAST(x'c29b' AS TEXT)) AS v";
    let whole = query(&env, &root, sql, &["--json", "--max-chars", "0"]);
    assert!(whole.status.success());
    written(&whole.stdout, &r"\u009b".repeat(200), "query, whole");
    // Its characters as written, the newline aside.
    let chars = String::from_utf8(whole.stdout.clone())
        .unwrap()
        .trim_end_matches('\n')
        .chars()
        .count();
    assert!(chars > 1_200, "{chars}");
    let fits = query(
        &env,
        &root,
        sql,
        &["--json", "--max-chars", &chars.to_string()],
    );
    assert!(fits.status.success());
    let fits_text = String::from_utf8(fits.stdout).unwrap();
    let fits: Value = serde_json::from_str(&fits_text).unwrap();
    assert!(fits.get("spilled").is_none(), "{fits_text}");
    assert_eq!(fits_text.trim_end_matches('\n').chars().count(), chars);
    let under = (chars - 1).to_string();
    let spilled = query(&env, &root, sql, &["--json", "--max-chars", &under]);
    assert!(spilled.status.success());
    let stub = &written(&spilled.stdout, r"\u009b", "the stub")[0];
    let path = Path::new(stub["spilled"]["path"].as_str().unwrap());
    let file = fs::read(path).unwrap();
    assert_eq!(
        file.len() as u64,
        stub["spilled"]["bytes"].as_u64().unwrap()
    );
    written(&file, &r"\u009b".repeat(200), "the spilled file");
    fs::remove_file(path).unwrap();
}

/// `text` (an envelope, compact) from its key `"preview":` to the key after
/// the preview, as written.
fn preview_as_written(text: &str) -> &str {
    let start = text.find(r#""preview":"#).unwrap() + r#""preview":"#.len();
    let end = text.find(r#","preview_truncated":"#).unwrap();
    &text[start..end]
}

/// Five values of 100,000 DEL and U+009B each (1.2 MB as written) spill,
/// and the stub's preview, counted as it is written, fits `--max-chars`
/// and comes close to it: its first row cut by as much as it must be, the
/// escapes counted at six.
#[test]
fn p5_core_29_a_preview_of_del_and_c1_fits_max_chars_as_written() {
    let env = TestEnv::new();
    let (root, _) = saved(&env);
    let five = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5) \
         SELECT replace(printf('%.*c', 100000, 'x'), 'x', CAST(x'7fc29b' AS TEXT)) AS v FROM c";
    for (max, args) in [(24_000, vec![]), (2_000, vec!["--max-chars", "2000"])] {
        let mut line = vec!["--json"];
        line.extend(args);
        let out = query(&env, &root, five, &line);
        assert!(out.status.success(), "{max}");
        let stub = &written(&out.stdout, r"\u007f\u009b", "the stub")[0];
        assert_eq!(stub["spilled"]["rows"], 5, "{max}");
        assert_eq!(stub["preview_truncated"], true, "{max}");
        let value = stub["preview"][0][0].as_str().unwrap();
        assert!(!value.is_empty(), "{max}");
        assert!(
            "\u{7f}\u{9b}".repeat(100_000).starts_with(value),
            "{max}: {value:?}"
        );
        let text = String::from_utf8(out.stdout).unwrap();
        let chars = preview_as_written(&text).chars().count();
        assert!(chars <= max, "{chars} > {max}");
        // Close to it: an escape is six characters, a cut takes whole ones.
        assert!(chars > max - 10, "{chars} < {max}");
        fs::remove_file(stub["spilled"]["path"].as_str().unwrap()).unwrap();
    }
}

/// Values of DEL (six bytes each as written) and of U+009B (two bytes in
/// UTF-8, six as written) are answered up to 16 MiB as written, and
/// refused (`sql_denied`) one row past: two rows of 999,999 DEL, five of
/// 499,999 U+009B. The spill holds them as written, under the bound.
#[test]
fn p5_core_29_an_answer_of_del_or_c1_is_held_to_16_mib_as_written() {
    const ANSWER_BYTES: u64 = 16 << 20;
    let env = TestEnv::new();
    let (root, _) = saved(&env);
    let repeated = |value: &str, rows: u32| {
        format!(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {rows}) \
             SELECT {value} AS v FROM c"
        )
    };
    for (kind, value, escaped, fit) in [
        (
            "del",
            "printf('%.*c', 999999, CAST(x'7f' AS TEXT))",
            r"\u007f",
            2,
        ),
        (
            "c1",
            "replace(printf('%.*c', 499999, 'x'), 'x', CAST(x'c29b' AS TEXT))",
            r"\u009b",
            5,
        ),
    ] {
        let past = query(&env, &root, &repeated(value, fit + 1), &["--json"]);
        assert_eq!(past.status.code(), Some(1), "{kind}");
        let error: Value = serde_json::from_slice(&past.stdout).unwrap();
        assert_eq!(error["error"]["code"], "sql_denied", "{kind}");
        let message = error["error"]["message"].as_str().unwrap();
        assert!(message.contains("16 MiB"), "{kind}: {message}");
        let out = query(&env, &root, &repeated(value, fit), &["--json"]);
        assert!(out.status.success(), "{kind}");
        let stub: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(stub["spilled"]["rows"], fit, "{kind}");
        let path = Path::new(stub["spilled"]["path"].as_str().unwrap());
        let file = fs::read(path).unwrap();
        let bytes = file.len() as u64;
        assert_eq!(bytes, stub["spilled"]["bytes"].as_u64().unwrap(), "{kind}");
        assert!(bytes > ANSWER_BYTES * 2 / 3, "{kind}: {bytes}");
        assert!(bytes < ANSWER_BYTES + (64 << 10), "{kind}: {bytes}");
        assert!(!holds_del_or_c1(&file), "{kind}");
        let whole: Value = serde_json::from_slice(&file).unwrap();
        assert_eq!(whole["result"]["row_count"], fit, "{kind}");
        let first = whole["result"]["rows"][0][0].as_str().unwrap();
        assert_eq!(
            first.chars().count(),
            if fit == 2 { 999_999 } else { 499_999 }
        );
        assert_eq!(
            file.windows(escaped.len())
                .filter(|w| *w == escaped.as_bytes())
                .count(),
            first.chars().count() * fit as usize,
            "{kind}"
        );
        fs::remove_file(path).unwrap();
    }
}

/// A 2026-07-28 `tools/call` of `tool`.
fn call(id: u64, tool: &str, arguments: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        },
        "name": tool,
        "arguments": arguments,
    }})
}

/// The responses of `duscope mcp --roots ROOT ARGS` to `requests`: each
/// one's line, as written, and what it reads as, in the order of the ids.
fn serve(env: &TestEnv, root: &Path, args: &[&str], requests: &[Value]) -> Vec<(Vec<u8>, Value)> {
    let mut child = env
        .cmd()
        .arg("mcp")
        .arg("--roots")
        .arg(root)
        .args(args)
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
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut responses: Vec<(Vec<u8>, Value)> = output
        .stdout
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| (line.to_vec(), serde_json::from_slice(line).unwrap()))
        .collect();
    responses.sort_by_key(|(_, message)| message["id"].as_u64());
    assert_eq!(responses.len(), requests.len(), "{responses:?}");
    responses
}

/// `structuredContent` as the response's `line` holds it, byte for byte.
fn structured(line: &[u8]) -> &str {
    let line = std::str::from_utf8(line).unwrap();
    let key = r#""structuredContent":"#;
    let start = line.find(key).unwrap_or_else(|| panic!("{line}")) + key.len();
    let (mut depth, mut in_string, mut escaped) = (0, false, false);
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

/// An MCP tool's result, the envelope in its structured content, is
/// written with DEL and C1 as escapes, and reads back as what the verb
/// answered.
#[test]
fn p5_core_29_an_mcp_tool_result_writes_del_and_c1_as_u_escapes() {
    let env = TestEnv::new();
    let (root, _) = saved(&env);
    let responses = serve(
        &env,
        &root,
        &[],
        &[
            call(1, "duscope_top", &json!({"path": root, "files": true})),
            call(2, "duscope_query", &json!({"path": root, "sql": VALUE_SQL})),
        ],
    );
    let (line, top) = &responses[0];
    let values = written(line, ESCAPED, "duscope_top");
    assert_eq!(top["result"]["isError"], false, "{top}");
    assert!(names(&values));
    let (line, answer) = &responses[1];
    written(line, VALUE_ESCAPED, "duscope_query");
    assert_eq!(
        answer["result"]["structuredContent"]["result"]["rows"][0][0],
        "\u{7f}\"\u{9b}\n\u{80}\u{9f}",
        "{answer}"
    );
}

/// A tool's envelope spills by its length as written, escapes counted at
/// six: `duscope_explain`'s and a dry run of `duscope_delete`'s, of the
/// name, are whole within the server's `--max-chars` (less the 1,000 it
/// keeps for the rest of the result) of their UTF-16 units as written, and
/// spill one under.
#[test]
fn p5_core_29_an_mcp_result_spills_by_its_length_as_written() {
    let env = TestEnv::new();
    let (root, _) = saved(&env);
    let dir = root.join(OsStr::from_bytes(NAME));
    let file = dir.join("f");
    let facts = run(
        &env,
        &["explain".as_ref(), file.as_os_str(), "--json".as_ref()],
    );
    let facts: Value = serde_json::from_slice(&facts.stdout).unwrap();
    let item = json!({
        "path": file,
        "handle": facts["result"]["handle"],
        "expect_bytes": facts["result"]["freeable_now_bytes"],
    });
    let requests = [
        call(1, "duscope_explain", &json!({"path": dir})),
        call(
            2,
            "duscope_delete",
            &json!({"items": [item], "dry_run": true}),
        ),
    ];
    let at = |max: usize| {
        let max = max.to_string();
        serve(
            &env,
            &root,
            &["--allow-delete", "--max-chars", &max],
            &requests,
        )
    };
    let whole = at(0);
    for (at_id, (line, response)) in whole.iter().enumerate() {
        assert_eq!(response["result"]["isError"], false, "{response}");
        written(line, ESCAPED, &format!("request {}", at_id + 1));
        let envelope = structured(line);
        assert!(!envelope.contains(r#""spilled":"#), "{envelope}");
        let units = envelope.encode_utf16().count();
        let fits = &at(units + 1_000)[at_id];
        assert_eq!(structured(&fits.0), envelope, "{units}");
        let spilled = &at(units + 999)[at_id];
        let stub = &spilled.1["result"]["structuredContent"];
        assert!(stub.get("spilled").is_some(), "{units}: {stub}");
        assert!(!holds_del_or_c1(&spilled.0), "{stub}");
        // The file holds the envelope as the whole result did.
        let path = Path::new(stub["spilled"]["path"].as_str().unwrap());
        let spill = fs::read(path).unwrap();
        assert_eq!(
            std::str::from_utf8(&spill).unwrap().trim_end_matches('\n'),
            envelope
        );
        fs::remove_file(path).unwrap();
    }
}
