//! P3-MCP-03: the registry: names, schemas and what `tools/call` answers,
//! with a runner that records what it is asked to run.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use duscope_testkit::TestEnv;
use serde_json::json;

use super::*;

/// A tool whose parts the test sets.
struct Fake {
    name: &'static str,
    schema: &'static str,
    annotations: Annotations,
    interactive: bool,
}

const READ_ONLY: Annotations = Annotations {
    read_only: true,
    destructive: false,
    idempotent: true,
};

const SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "path": { "type": "string", "description": "A path, with  two spaces and a \" quote" },
    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
    "size": { "type": "string", "enum": ["allocated", "apparent"] },
    "fields": { "type": "array", "items": { "type": "string", "pattern": "^[a-z_]+$" }, "maxItems": 3 },
    "detail": { "type": "boolean" }
  },
  "required": ["path"],
  "additionalProperties": false
}"#;

fn fake(name: &'static str) -> Fake {
    Fake {
        name,
        schema: SCHEMA,
        annotations: READ_ONLY,
        interactive: false,
    }
}

impl Tool for Fake {
    fn name(&self) -> &'static str {
        self.name
    }

    fn description(&self) -> &'static str {
        "A fake tool."
    }

    fn input_schema(&self) -> &'static str {
        self.schema
    }

    fn annotations(&self) -> Annotations {
        self.annotations
    }

    fn requires_user_interaction(&self) -> bool {
        self.interactive
    }

    fn invocation(
        &self,
        arguments: &Map<String, Value>,
        context: &Context<'_>,
    ) -> Result<Invocation, Refusal> {
        let path = path_argument(arguments, "path", None, context.roots)?;
        Ok(Invocation {
            verb: "top",
            args: vec![path.into()],
        })
    }

    fn summary(&self, envelope: &Value) -> String {
        format!("rows: {}\nend", envelope["returned_count"])
    }
}

/// Answers every run with `json`, refuses with the refusal's code, and
/// records what it ran.
struct Recorder {
    json: &'static str,
    ok: bool,
    ran: Mutex<Vec<Invocation>>,
    refused: Mutex<Vec<Refusal>>,
}

impl Recorder {
    fn new(json: &'static str, ok: bool) -> Recorder {
        Recorder {
            json,
            ok,
            ran: Mutex::new(Vec::new()),
            refused: Mutex::new(Vec::new()),
        }
    }
}

impl Runner for Recorder {
    fn run(&self, invocation: &Invocation) -> Outcome {
        self.ran.lock().unwrap().push(invocation.clone());
        Outcome {
            json: self.json.to_owned(),
            ok: self.ok,
        }
    }

    fn refuse(&self, refusal: &Refusal) -> Outcome {
        self.refused.lock().unwrap().push(refusal.clone());
        Outcome {
            json: json!({
                "ok": false,
                "error": { "code": refusal.code, "message": refusal.message, "hint": refusal.hint }
            })
            .to_string(),
            ok: false,
        }
    }
}

struct Setup {
    env: TestEnv,
    roots: Roots,
}

impl Setup {
    fn new() -> Setup {
        let env = TestEnv::new();
        let roots = Roots::new([env.work_dir()]).unwrap();
        Setup { env, roots }
    }

    fn call(
        &self,
        registry: &Registry,
        runner: &Recorder,
        params: &Value,
    ) -> Result<CallResult, RpcError> {
        let context = Context {
            roots: &self.roots,
            index_dir: &self.env.index_dir(),
        };
        registry.call(params.as_object(), &context, runner)
    }

    fn root(&self) -> String {
        self.roots.paths()[0].display().to_string()
    }
}

fn registry_with(tools: Vec<Fake>) -> Registry {
    let mut registry = Registry::new(24_000, false);
    for tool in tools {
        registry.register(Box::new(tool)).unwrap();
    }
    registry
}

#[test]
fn p3_mcp_03_tool_names_follow_the_clients_limits() {
    let mut registry = Registry::new(24_000, false);
    let long: &'static str = Box::leak("t".repeat(MAX_NAME_CHARS + 1).into_boxed_str());
    for name in ["", "has space", "dot.ted", "slash/ed", long] {
        let error = registry.register(Box::new(fake(name))).unwrap_err();
        assert!(error.message.contains("name"), "{name:?}: {error}");
    }
    let longest: &'static str = Box::leak("t".repeat(MAX_NAME_CHARS).into_boxed_str());
    registry.register(Box::new(fake(longest))).unwrap();
    registry.register(Box::new(fake("duscope_top-2"))).unwrap();
    let twice = registry
        .register(Box::new(fake("duscope_top-2")))
        .unwrap_err();
    assert!(twice.message.contains("twice"), "{twice}");
}

#[test]
fn p3_mcp_03_a_schema_uses_only_the_keywords_the_server_checks() {
    let cases = [
        (
            r#"{"type":"object","additionalProperties":false,"oneOf":[]}"#,
            "oneOf",
        ),
        (
            r#"{"type":"object","properties":{}}"#,
            "additionalProperties",
        ),
        (
            r#"{"type":"array","additionalProperties":false}"#,
            "type must be object",
        ),
        (
            r#"{"type":"object","additionalProperties":false,"properties":{"a":{"type":"string","format":"uri"}}}"#,
            "format",
        ),
        (
            r#"{"type":"object","additionalProperties":false,"properties":{"a":{"type":"array"}}}"#,
            "needs items",
        ),
        (
            r#"{"type":"object","additionalProperties":false,"required":["b"],"properties":{"a":{"type":"string"}}}"#,
            "not a property",
        ),
        (
            r#"{"type":"object","additionalProperties":false,"properties":{"a":{"type":"string","pattern":"("}}}"#,
            "pattern",
        ),
        ("not json", "not JSON"),
    ];
    for (schema, expected) in cases {
        let mut registry = Registry::new(24_000, false);
        let tool = Fake {
            schema,
            ..fake("t")
        };
        let error = registry.register(Box::new(tool)).unwrap_err();
        assert!(error.message.contains(expected), "{schema}: {error}");
    }
}

#[test]
fn p3_mcp_03_a_tool_that_deletes_is_listed_only_under_allow_delete() {
    let deletes = || Fake {
        annotations: Annotations {
            read_only: false,
            destructive: true,
            idempotent: false,
        },
        interactive: true,
        ..fake("duscope_delete")
    };
    let mut read_only = Registry::new(24_000, false);
    read_only.register(Box::new(deletes())).unwrap();
    assert_eq!(read_only.names().count(), 0);
    let mut allowed = Registry::new(24_000, true);
    allowed.register(Box::new(deletes())).unwrap();
    let listed = serde_json::to_value(allowed.list()).unwrap();
    assert_eq!(listed[0]["annotations"]["destructiveHint"], true);
    assert_eq!(
        listed[0]["_meta"]["anthropic/requiresUserInteraction"],
        true
    );
}

#[test]
fn p3_mcp_03_tools_list_carries_names_annotations_schemas_and_the_size_cap() {
    let mut registry = Registry::new(1234, false);
    registry.register(Box::new(fake("b_tool"))).unwrap();
    registry.register(Box::new(fake("a_tool"))).unwrap();
    let text = serde_json::to_string(&registry.list()).unwrap();
    let expected = concat!(
        r#"[{"name":"a_tool","description":"A fake tool.","inputSchema":"#,
        r#"{"type":"object","properties":{"path":{"type":"string","description":"A path, with  two spaces and a \" quote"},"#,
        r#""limit":{"type":"integer","minimum":1,"maximum":100},"size":{"type":"string","enum":["allocated","apparent"]},"#,
        r#""fields":{"type":"array","items":{"type":"string","pattern":"^[a-z_]+$"},"maxItems":3},"detail":{"type":"boolean"}},"#,
        r#""required":["path"],"additionalProperties":false},"#,
        r#""annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"#,
        r#""_meta":{"anthropic/maxResultSizeChars":1234}},"#,
    );
    assert!(text.starts_with(expected), "{text}");
    let listed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed[1]["name"], "b_tool", "sorted by name");
}

#[test]
fn p3_mcp_03_arguments_are_checked_against_the_schema() {
    let setup = Setup::new();
    let registry = registry_with(vec![fake("t")]);
    let root = setup.root();
    let cases = [
        (json!({}), "the argument path is required"),
        (json!({"path": root, "other": 1}), "unknown argument other"),
        (json!({"path": 3}), "path must be a string"),
        (
            json!({"path": root, "limit": 0}),
            "limit must be an integer from 1 to 100",
        ),
        (
            json!({"path": root, "limit": 2.5}),
            "limit must be an integer",
        ),
        (
            json!({"path": root, "limit": "5"}),
            "limit must be an integer",
        ),
        (
            json!({"path": root, "size": "big"}),
            "one of \"allocated\", \"apparent\"",
        ),
        (
            json!({"path": root, "fields": ["Name"]}),
            "matching ^[a-z_]+$",
        ),
        (
            json!({"path": root, "fields": ["a", "b", "c", "d"]}),
            "at most 3 long",
        ),
        (
            json!({"path": root, "fields": "name"}),
            "fields must be an array",
        ),
        (
            json!({"path": root, "detail": "yes"}),
            "detail must be true or false",
        ),
    ];
    for (arguments, expected) in cases {
        let runner = Recorder::new("{}", true);
        let result = setup
            .call(
                &registry,
                &runner,
                &json!({"name": "t", "arguments": arguments}),
            )
            .unwrap();
        assert!(result.is_error(), "{arguments}");
        let refused = runner.refused.lock().unwrap();
        assert_eq!(refused.len(), 1, "{arguments}");
        assert_eq!(refused[0].code, "usage");
        assert!(
            refused[0].message.contains(expected),
            "{arguments}: {}",
            refused[0].message
        );
        assert!(runner.ran.lock().unwrap().is_empty(), "nothing ran");
    }
}

#[test]
fn p3_mcp_03_a_call_carries_the_verbs_envelope_byte_for_byte() {
    let setup = Setup::new();
    let registry = registry_with(vec![fake("t")]);
    let envelope = r#"{"ok":true,"z_last":1,"a_first":2,"returned_count":7,"entries":[]}"#;
    let runner = Recorder::new(envelope, true);
    let result = setup
        .call(
            &registry,
            &runner,
            &json!({"name": "t", "arguments": {"path": setup.root(), "limit": 5}}),
        )
        .unwrap();
    assert!(!result.is_error());
    assert_eq!(result.structured_content(), envelope);
    let text = serde_json::to_string(&result).unwrap();
    assert_eq!(
        text,
        format!(
            r#"{{"content":[{{"type":"text","text":"rows: 7\\x0aend"}}],"structuredContent":{envelope},"isError":false}}"#
        )
    );
    let ran = runner.ran.lock().unwrap();
    assert_eq!(
        ran.as_slice(),
        [Invocation {
            verb: "top",
            args: vec![setup.roots.paths()[0].clone().into()],
        }]
    );
}

#[test]
fn p3_mcp_03_a_failed_verb_is_an_error_result_with_actionable_text() {
    let setup = Setup::new();
    let registry = registry_with(vec![fake("t")]);
    let envelope = r#"{"ok":false,"error":{"code":"scan_not_found","message":"no saved scan holds /x","hint":"Call duscope_scan first"}}"#;
    let runner = Recorder::new(envelope, false);
    let result = setup
        .call(
            &registry,
            &runner,
            &json!({"name": "t", "arguments": {"path": setup.root()}}),
        )
        .unwrap();
    assert!(result.is_error());
    assert_eq!(result.structured_content(), envelope);
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(
        value["content"][0]["text"],
        "no saved scan holds /x. Call duscope_scan first"
    );
}

#[test]
fn p3_mcp_03_a_path_outside_the_roots_is_refused_before_the_verb_runs() {
    let setup = Setup::new();
    let registry = registry_with(vec![fake("t")]);
    let runner = Recorder::new("{}", true);
    let result = setup
        .call(
            &registry,
            &runner,
            &json!({"name": "t", "arguments": {"path": "/"}}),
        )
        .unwrap();
    assert!(result.is_error());
    assert!(runner.ran.lock().unwrap().is_empty());
    assert_eq!(runner.refused.lock().unwrap()[0].code, "refused_path");
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["structuredContent"]["error"]["code"], "refused_path");
}

#[test]
fn p3_mcp_03_an_unknown_tool_or_malformed_params_are_protocol_errors() {
    let setup = Setup::new();
    let registry = registry_with(vec![fake("t")]);
    let runner = Recorder::new("{}", true);
    for params in [
        json!({"name": "nope", "arguments": {}}),
        json!({"arguments": {}}),
        json!({"name": 3}),
        json!({"name": "t", "arguments": []}),
        json!({"name": "t", "arguments": "path=/"}),
    ] {
        let error = setup.call(&registry, &runner, &params).unwrap_err();
        assert_eq!(error.code, crate::jsonrpc::INVALID_PARAMS, "{params}");
    }
    let context = Context {
        roots: &setup.roots,
        index_dir: &setup.env.index_dir(),
    };
    let error = registry.call(None, &context, &runner).unwrap_err();
    assert_eq!(error.code, crate::jsonrpc::INVALID_PARAMS);
    // Absent or null arguments are none.
    let runner = Recorder::new("{}", true);
    let registry = registry_with(vec![fake("t")]);
    for params in [
        json!({"name": "t"}),
        json!({"name": "t", "arguments": null}),
    ] {
        let result = setup.call(&registry, &runner, &params).unwrap();
        assert!(result.is_error(), "path is required");
    }
}

#[test]
fn p3_mcp_03_an_envelope_on_several_lines_goes_out_on_one() {
    let setup = Setup::new();
    let registry = registry_with(vec![fake("t")]);
    let runner = Recorder::new("{\n  \"ok\": true,\n  \"returned_count\": 1\n}", true);
    let result = setup
        .call(
            &registry,
            &runner,
            &json!({"name": "t", "arguments": {"path": setup.root()}}),
        )
        .unwrap();
    assert!(!result.structured_content().contains('\n'));
    assert_eq!(
        serde_json::from_str::<Value>(result.structured_content()).unwrap(),
        json!({"ok": true, "returned_count": 1})
    );
}

#[test]
fn p3_mcp_03_minify_keeps_strings_as_written() {
    assert_eq!(
        minify("{ \"a b\" : [ 1 ,\n 2 ], \"c\":\"x \\\" y\" }"),
        r#"{"a b":[1,2],"c":"x \" y"}"#
    );
}

#[test]
fn p5_sec_05_each_tool_names_its_verb_before_its_arguments_are_checked() {
    let env = TestEnv::new();
    let roots = Roots::new([env.work_dir()]).unwrap();
    let index_dir = env.index_dir();
    let context = Context {
        roots: &roots,
        index_dir: &index_dir,
    };
    for tool in shipped() {
        let name = tool.name();
        let expected = match name {
            "duscope_delete" => "clean".to_owned(),
            other => other.strip_prefix("duscope_").unwrap().replace('_', "-"),
        };
        assert_eq!(tool.verb(), Some(expected.as_str()), "{name}");
        // Where no argument is needed, the command line says the same.
        if let Ok(invocation) = tool.invocation(&Map::new(), &context) {
            assert_eq!(invocation.verb, expected, "{name}");
        }
    }
}

#[test]
fn p5_sec_05_the_largest_real_requests_fit_in_a_message() {
    let limit = crate::transport::MAX_MESSAGE_BYTES;
    let line = |tool: &str, arguments: Value| {
        json!({
            "jsonrpc": "2.0",
            "id": u64::MAX,
            "method": "tools/call",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/clientInfo": {"name": "client", "version": "1.0.0"},
                },
                "name": tool,
                "arguments": arguments,
            },
        })
        .to_string()
        .len()
    };
    // duscope_delete: as many items as its schema allows, each with the
    // longest handle and the largest size.
    let schema: Value = serde_json::from_str(delete::Delete.input_schema()).unwrap();
    let items = &schema["properties"]["items"];
    let count = usize::try_from(items["maxItems"].as_u64().unwrap()).unwrap();
    let longest = items["items"]["properties"]["handle"]["maxLength"]
        .as_u64()
        .unwrap();
    let handle = "h".repeat(usize::try_from(longest).unwrap());
    let item = json!({"handle": handle, "expect_bytes": u64::MAX});
    let delete = line(
        "duscope_delete",
        json!({"items": vec![item; count], "dry_run": false}),
    );
    assert!(delete < limit, "duscope_delete: {delete} bytes of {limit}");
    // duscope_query: the sandbox's longest statement (100,000 bytes, its
    // SQLITE_LIMIT_SQL_LENGTH), each byte one JSON writes in six.
    let sql = "\u{1}".repeat(100_000);
    let query = line("duscope_query", json!({"sql": sql, "scan_id": "latest"}));
    assert!(query < limit, "duscope_query: {query} bytes of {limit}");
}

/// What a tool answers a cursor that pages `scan`, and how many saved scans
/// it opened for that.
fn paged(env: &TestEnv, scan: &str) -> (Option<&'static str>, usize) {
    let cursor = Cursor {
        scan: scan.to_owned(),
        after: duscope_core::query::cursor::After {
            value: 0,
            id: 0,
            seen: 0,
        },
        filters: "0".repeat(16),
    };
    let arguments = json!({"cursor": cursor.encode()});
    let context = Context {
        roots: &Roots::new([env.work_dir()]).unwrap(),
        index_dir: &env.index_dir(),
    };
    let before = crate::roots::hook::opened();
    let refusal = paged_scan(arguments.as_object().unwrap(), &context).err();
    let opened = crate::roots::hook::opened() - before;
    (refusal.map(|refusal| refusal.code), opened)
}

#[test]
fn p5_sec_08_a_cursor_opens_no_saved_scan_unless_it_gives_a_whole_id() {
    let env = TestEnv::new();
    let scans = env.index_dir().join("scans");
    std::fs::create_dir_all(&scans).unwrap();
    std::fs::write(scans.join("0123456789ab.db"), b"a scan the roots hide").unwrap();
    for scan in [
        "0123",
        "0123456789a",
        "0123456789abc",
        "0123456789AB",
        "latest",
        "",
    ] {
        assert_eq!(paged(&env, scan), (Some("invalid_cursor"), 0), "{scan:?}");
    }
    assert_eq!(paged(&env, "0123456789ab"), (Some("invalid_cursor"), 1));
}

#[test]
fn p5_sec_08_a_cursor_does_not_hide_an_index_directory_that_is_not_trusted() {
    let env = TestEnv::new();
    std::fs::create_dir_all(env.index_dir()).unwrap();
    std::os::unix::fs::symlink(env.work_dir(), env.index_dir().join("scans")).unwrap();
    assert_eq!(paged(&env, "0123456789ab"), (Some("untrusted_index"), 0));
    // One refused unread says nothing of that directory.
    assert_eq!(paged(&env, "0123"), (Some("invalid_cursor"), 0));
}

#[test]
fn p5_cli_13_the_text_block_shows_a_names_escapes_and_the_envelope_keeps_it() {
    let setup = Setup::new();
    let registry = registry_with(vec![fake("t")]);
    // A message naming a file whose name holds a CSI, an OSC title, BEL, C1,
    // DEL, a right-to-left override, a zero-width space, a line separator
    // and a line break.
    let envelope = r#"{"ok":false,"error":{"code":"io_error","message":"cannot read /t/a\u001b[31m\u001b]0;T\u0007\u009b\u007f\u202ecod.exe\u200b\u2028\nz","hint":"Check \\ \"it\""}}"#;
    let runner = Recorder::new(envelope, false);
    let result = setup
        .call(
            &registry,
            &runner,
            &json!({"name": "t", "arguments": {"path": setup.root()}}),
        )
        .unwrap();
    assert!(result.is_error());
    // The envelope, as the verb wrote it: data for the client.
    assert_eq!(result.structured_content(), envelope);
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(
        value["content"][0]["text"],
        "cannot read /t/a\\x1b[31m\\x1b]0;T\\x07\\x9b\\x7f\\x202ecod.exe\\x200b\\x2028\\x0az. Check \\\\ \"it\""
    );
}

#[test]
fn p5_cli_13_the_text_block_escapes_what_the_command_line_escapes() {
    // A backslash shows doubled, so a name cannot pass for an escape.
    assert_eq!(printable("plain \\ name"), "plain \\\\ name");
    assert_eq!(printable("a\\x1b"), "a\\\\x1b");
    assert_eq!(
        printable(
            "\u{1b}\u{7f}\u{80}\u{9f}\u{61c}\u{200b}\u{200d}\u{200e}\u{2029}\u{202a}\u{2060}\u{2066}\u{feff}"
        ),
        "\\x1b\\x7f\\x80\\x9f\\x61c\\x200b\\x200d\\x200e\\x2029\\x202a\\x2060\\x2066\\xfeff"
    );
    // A line break and a carriage return are escapes, as on the command
    // line: the text stays one line, and `a<LF>b` does not read as `a b`.
    assert_eq!(one_line("a\r\n\u{202e}b\n"), "a\\x0d\\x0a\\x202eb\\x0a");
    assert_eq!(one_line("a b"), "a b");
}

/// Every word of what sends the agent to the person after a dry run.
const ASK_WHOLE: &str = "Show the plan to the person. Only on their explicit yes, call \
                         duscope_delete again with the same items and dry_run set to false";

/// A registry of the shipped tools, `duscope_delete` among them.
fn shipped_registry() -> Registry {
    let mut registry = Registry::new(24_000, true);
    for tool in shipped() {
        registry.register(tool).unwrap();
    }
    registry
}

/// The text block of a dry run of `paths` whose verb wrote `envelope`.
fn dry_run_text_of(setup: &Setup, paths: &[String], envelope: &Value) -> String {
    let registry = shipped_registry();
    let index_dir = setup.env.index_dir();
    let context = Context {
        roots: &setup.roots,
        index_dir: &index_dir,
    };
    let items: Vec<Value> = paths
        .iter()
        .map(|path| json!({"path": path, "handle": "aA0-_", "expect_bytes": 4096}))
        .collect();
    let params = json!({"name": "duscope_delete", "arguments": {"items": items}});
    let prepared = registry.prepare(params.as_object(), &context).unwrap();
    let result = prepared
        .result(Outcome {
            json: envelope.to_string(),
            ok: true,
        })
        .unwrap();
    serde_json::to_value(&result).unwrap()["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn p5_cli_13_a_dry_runs_sentences_stay_whole_whatever_its_names_escape_to() {
    let setup = Setup::new();
    let root = setup.root();
    // Names whose quotes and backslashes the text block shows as two
    // characters each, then JSON as four: the paths take what fits, the
    // sentences around them never shorten.
    let mut cases: Vec<Vec<String>> = Vec::new();
    for n in (0..=300).step_by(3) {
        cases.push(vec![format!("{root}/q{}", "\"".repeat(n))]);
        cases.push(vec![format!("{root}/b{}", "\\".repeat(n))]);
        cases.push(vec![
            format!("{root}/a.bin"),
            format!("{root}/m{}", "\"\\".repeat(n)),
        ]);
    }
    cases.push(
        (0..10)
            .map(|n| format!("{root}/{n}{}", "\\\"".repeat(20)))
            .collect(),
    );
    for paths in &cases {
        let items: Vec<Value> = paths
            .iter()
            .map(|path| {
                json!({"path": path, "kind": "file", "allocated_bytes": 4096,
                               "frees_bytes": 4096, "action": "trash", "reason": null,
                               "outcome": null, "error": null})
            })
            .collect();
        let envelopes = [
            json!({"ok": true, "result": {"plan": {"items": items, "total_allocated_bytes": 4096,
                    "total_frees_bytes": 4096, "method": "trash", "confirmation_required": true},
                    "trashed_count": 0, "trashed_bytes": 0}, "warnings": [], "next": []}),
            json!({"ok": true, "spilled": {"path": "/index/out/3f9a0c1d2e4b-mcp-clean.json",
                    "rows": paths.len(), "bytes": 812_345}, "preview": [],
                    "preview_truncated": true, "warnings": []}),
        ];
        for envelope in &envelopes {
            let text = dry_run_text_of(&setup, paths, envelope);
            assert!(text.contains(ASK_WHOLE), "{paths:?}: {text}");
            assert!(!text.ends_with('…'), "{paths:?}: {text}");
            assert!(
                fit::written(&text, Count::Utf16) <= TEXT_CHARS,
                "{paths:?}: {text}"
            );
            // A path it names, it names whole, as people are shown it.
            let named = paths
                .iter()
                .filter(|path| text.contains(printable(&format!("{path:?}")).as_ref()))
                .count();
            assert!(
                named > 0 || text.contains("too long to name here"),
                "{paths:?}: {text}"
            );
        }
    }
}

#[test]
fn p5_cli_13_a_refusals_reason_and_hint_stay_whole_whatever_its_path_escapes_to() {
    use std::os::unix::ffi::OsStrExt;

    use duscope_core::handle::{Handle, HandlePayload, Key};

    let setup = Setup::new();
    let root = PathBuf::from(setup.root());
    let index_dir = setup.env.index_dir();
    let handle_of = |path: &Path| {
        let key = Key::open(&index_dir).unwrap();
        let payload = HandlePayload {
            path: path.as_os_str().as_bytes().to_vec(),
            dev: 0,
            ino: 0,
            allocated: 4096,
            scan_id: "3f9a0c1d2e4b".to_owned(),
            expires_at: duscope_core::query::clock::now() + duscope_core::handle::LIFETIME_NS,
        };
        Handle::issue(&key, &payload)
    };
    std::fs::write(root.join("one.bin"), b"1").unwrap();
    let named = handle_of(&root.join("one.bin"));
    let not_utf8 = handle_of(&root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.bin")));
    let registry = shipped_registry();
    let runner = Recorder::new("{}", true);
    let sent = [
        // 160 characters quoted, four times that as the block writes it.
        "\\".repeat(79),
        "\\".repeat(400),
        "\"".repeat(400),
        format!("{}/{}", root.display(), "\\\"".repeat(300)),
        format!("{}/{}end.bin", root.display(), "\u{1}\\".repeat(200)),
    ];
    for sent in &sent {
        for (handle, reason) in [
            (&named, " is not the path its handle names"),
            (
                &not_utf8,
                " cannot name its entry: the path its handle names is not UTF-8",
            ),
        ] {
            let item = json!({"path": sent, "handle": handle, "expect_bytes": 1});
            let result = setup
                .call(
                    &registry,
                    &runner,
                    &json!({"name": "duscope_delete", "arguments": {"items": [item]}}),
                )
                .unwrap();
            assert!(result.is_error());
            let refusal = runner.refused.lock().unwrap().pop().unwrap();
            let value = serde_json::to_value(&result).unwrap();
            let text = value["content"][0]["text"].as_str().unwrap();
            assert!(fit::written(text, Count::Utf16) <= TEXT_CHARS, "{text}");
            assert!(text.starts_with("items[0].path \""), "{text}");
            assert!(text.contains(reason), "{text}");
            assert!(text.ends_with(&refusal.hint), "{text}");
            // The path takes at most 160 of the block's characters, as the
            // block writes it.
            let path = &text["items[0].path ".len()..text.find(reason).unwrap()];
            assert!(fit::written(path, Count::Utf16) <= 160, "{path}");
        }
    }
}

/// A handle to `path`, signed with the key in `index_dir`, as a scan
/// issues one.
fn handle_to(index_dir: &Path, path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;

    use duscope_core::handle::{Handle, HandlePayload, Key};

    let key = Key::open(index_dir).unwrap();
    let payload = HandlePayload {
        path: path.as_os_str().as_bytes().to_vec(),
        dev: 0,
        ino: 0,
        allocated: 4096,
        scan_id: "3f9a0c1d2e4b".to_owned(),
        expires_at: duscope_core::query::clock::now() + duscope_core::handle::LIFETIME_NS,
    };
    Handle::issue(&key, &payload)
}

/// The text block of a `duscope_delete` call of `items` (path and handle),
/// which `runner` answers, and the result's error flag.
fn delete_text(setup: &Setup, runner: &Recorder, items: &[(&str, &str)]) -> (String, bool) {
    let items: Vec<Value> = items
        .iter()
        .map(|(path, handle)| json!({"path": path, "handle": handle, "expect_bytes": 4096}))
        .collect();
    let result = setup
        .call(
            &shipped_registry(),
            runner,
            &json!({"name": "duscope_delete", "arguments": {"items": items}}),
        )
        .unwrap();
    let value = serde_json::to_value(&result).unwrap();
    let text = value["content"][0]["text"].as_str().unwrap().to_owned();
    (text, result.is_error())
}

#[test]
fn p5_cli_13_a_handle_outside_the_roots_is_refused_with_its_hint_whatever_its_path() {
    let setup = Setup::new();
    let index_dir = setup.env.index_dir();
    let runner = Recorder::new("{}", true);
    let outside = "/duscope-not-a-root";
    for path in [
        format!("{outside}/{}", "a".repeat(1000)),
        format!("{outside}/{}", "\u{1f600}".repeat(300)),
        format!("{outside}/{}", "\\\"".repeat(300)),
        format!("{outside}/{}", "\u{1b}".repeat(300)),
    ] {
        let handle = handle_to(&index_dir, Path::new(&path));
        // The item names the handle's path, or another: the roots are
        // checked first, and the refusal names the handle's.
        for sent in [path.as_str(), "/duscope-not-a-root/other.bin"] {
            let (text, is_error) = delete_text(&setup, &runner, &[(sent, &handle)]);
            assert!(is_error, "{text}");
            let refusal = runner.refused.lock().unwrap().pop().unwrap();
            assert!(fit::written(&text, Count::Utf16) <= TEXT_CHARS, "{text}");
            assert!(text.contains(" is outside the roots. "), "{text}");
            assert!(text.ends_with(&refusal.hint), "{text}");
            // The path, past the cap, is shown by its start and its end.
            assert!(text.starts_with(&format!("\"{outside}/")), "{text}");
            let shown = &text[..text.find(" is outside the roots").unwrap()];
            assert!(fit::written(shown, Count::Utf16) <= 160, "{shown}");
            assert!(shown.contains('…'), "{shown}");
        }
    }
    // A path within the cap is named as before.
    let path = format!("{outside}/short.bin");
    let handle = handle_to(&index_dir, Path::new(&path));
    let (text, _) = delete_text(&setup, &runner, &[(&path, &handle)]);
    assert!(
        text.starts_with(&format!("{path} is outside the roots. ")),
        "{text}"
    );
}

#[test]
fn p5_cli_13_a_failure_naming_two_items_keeps_its_reason_and_hint_whatever_their_paths() {
    let setup = Setup::new();
    let index_dir = setup.env.index_dir();
    let root = PathBuf::from(setup.root());
    // An item inside another, each path past the cap: the failures that name
    // two items' paths, as clean writes them.
    let outer = root.join("a".repeat(200)).join("\u{1f600}".repeat(60));
    let inner = outer.join("c".repeat(200));
    std::fs::create_dir_all(&inner).unwrap();
    let (outer, inner) = (outer.display().to_string(), inner.display().to_string());
    let hint = "Rerun duscope clean naming each item once, and none inside another";
    let items = [
        (inner.as_str(), handle_to(&index_dir, Path::new(&inner))),
        (outer.as_str(), handle_to(&index_dir, Path::new(&outer))),
    ];
    let items: Vec<(&str, &str)> = items.iter().map(|(p, h)| (*p, h.as_str())).collect();
    for (message, reason) in [
        (
            format!("{inner} lies inside {outer}, which the plan moves already"),
            ", which the plan moves already. ",
        ),
        (
            format!("{outer} and {inner} are one directory"),
            " are one directory. ",
        ),
        (format!("{inner} is named twice"), " is named twice. "),
    ] {
        let envelope = json!({"ok": false, "error": {"code": "usage", "message": message,
                              "hint": hint, "fixable_by": "agent"}, "warnings": []});
        let runner = Recorder::new(Box::leak(envelope.to_string().into_boxed_str()), false);
        let (text, is_error) = delete_text(&setup, &runner, &items);
        assert!(is_error, "{text}");
        assert!(fit::written(&text, Count::Utf16) <= TEXT_CHARS, "{text}");
        assert!(text.contains(reason), "{text}");
        assert!(text.ends_with(hint), "{text}");
        // Each path by its start and its end, the outer never taken for the
        // start of the inner.
        assert!(text.starts_with('"'), "{text}");
        assert!(!text.contains(&outer), "{text}");
    }
}

/// What the shipped tool `name` makes of `arguments` under the setup's
/// roots: the command line its verb runs, or the refusal it answers.
fn shipped_call(setup: &Setup, name: &str, arguments: &Value) -> Result<Invocation, Refusal> {
    let registry = shipped_registry();
    let runner = Recorder::new("{}", true);
    setup
        .call(
            &registry,
            &runner,
            &json!({"name": name, "arguments": arguments}),
        )
        .unwrap();
    if let Some(refusal) = runner.refused.lock().unwrap().first() {
        return Err(refusal.clone());
    }
    Ok(runner.ran.lock().unwrap()[0].clone())
}

/// Whether `invocation`'s command line holds `arg`.
fn holds(invocation: &Invocation, arg: &str) -> bool {
    invocation.args.iter().any(|a| a == arg)
}

#[test]
fn p5_mcp_06_an_integer_written_with_a_zero_fraction_is_an_integer() {
    let setup = Setup::new();
    let root = setup.root();
    // JSON Schema counts any number with no fraction an integer; the verb
    // is given it in digits.
    for (limit, flag) in [
        (json!(5.0), "--limit=5"),
        (json!(1e2), "--limit=100"),
        (json!(5), "--limit=5"),
    ] {
        let ran = shipped_call(
            &setup,
            "duscope_top",
            &json!({"path": root, "limit": limit}),
        )
        .unwrap_or_else(|refusal| panic!("{limit}: {refusal}"));
        assert!(holds(&ran, flag), "{limit}: {ran:?}");
    }
    let ran = shipped_call(
        &setup,
        "duscope_top",
        &json!({"path": root, "depth": 4_294_967_295.0}),
    )
    .unwrap();
    assert!(holds(&ran, "--depth=4294967295"), "{ran:?}");
    // A fraction, or a value past a bound however written, is refused by
    // the schema, before any verb runs.
    for limit in [json!(2.5), json!(101.0), json!(1e3), json!(0.0)] {
        let refusal = shipped_call(
            &setup,
            "duscope_top",
            &json!({"path": root, "limit": limit}),
        )
        .unwrap_err();
        assert_eq!(refusal.code, "usage", "{limit}");
        assert!(
            refusal.message.contains("must be an integer from 1 to 100"),
            "{limit}: {refusal}"
        );
    }
    // An integer inside an array's objects, as duscope_delete's items hold
    // one, is written in digits too.
    let delete = shipped()
        .into_iter()
        .find(|tool| tool.name() == "duscope_delete")
        .unwrap();
    let schema = Schema::read(&serde_json::from_str(delete.input_schema()).unwrap()).unwrap();
    let item = |bytes: Value| json!({"path": "/r/x", "handle": "h", "expect_bytes": bytes});
    let arguments = json!({"items": [item(json!(2000.0)), item(json!(7))], "dry_run": true});
    let arguments = arguments.as_object().unwrap();
    assert_eq!(schema.check("duscope_delete", arguments), Ok(()));
    let written = schema.integers(arguments);
    assert_eq!(written["items"][0]["expect_bytes"].as_u64(), Some(2000));
    assert!(written["items"][0]["expect_bytes"].is_u64());
    assert_eq!(written["items"][1], item(json!(7)));
    assert_eq!(written["dry_run"], true);
    // Arguments with every integer in digits are taken as they are.
    let plain = json!({"items": [item(json!(7))]});
    assert!(matches!(
        schema.integers(plain.as_object().unwrap()),
        Cow::Borrowed(_)
    ));
}

#[test]
fn p5_mcp_06_an_integer_enum_compares_numbers_by_value() {
    let read = |text: &str| Schema::read(&serde_json::from_str(text).unwrap()).unwrap();
    let schema = read(
        r#"{"type":"object","properties":{"n":{"type":"integer","enum":[1,2]},
            "x":{"type":"number","enum":[0.5,3]}},"additionalProperties":false}"#,
    );
    let args = |value: Value| value.as_object().unwrap().clone();
    for ok in [
        json!({"n": 1}),
        json!({"n": 2.0}),
        json!({"x": 0.5}),
        json!({"x": 3.0}),
    ] {
        assert_eq!(validate(&schema, &args(ok.clone())), Ok(()), "{ok}");
    }
    for refused in [json!({"n": 3}), json!({"n": 1.5}), json!({"x": 1})] {
        assert!(
            validate(&schema, &args(refused.clone())).is_err(),
            "{refused}"
        );
    }
}

#[test]
fn p5_mcp_06_a_length_is_for_strings_and_an_item_count_for_arrays() {
    let read = |property: &str| {
        Schema::read(
            &serde_json::from_str(&format!(
                r#"{{"type":"object","properties":{{"p":{property}}},"additionalProperties":false}}"#
            ))
            .unwrap(),
        )
    };
    // JSON Schema checks a length on a string alone: anywhere else the
    // server refuses the keyword, as it refuses one it does not check.
    for property in [
        r#"{"type":"array","items":{"type":"string"},"maxLength":3}"#,
        r#"{"type":"array","items":{"type":"string"},"minLength":1}"#,
        r#"{"type":"integer","minimum":0,"maximum":9,"maxLength":1}"#,
        r#"{"type":"boolean","minLength":1}"#,
        r#"{"type":"array","items":{"type":"string","maxItems":2}}"#,
    ] {
        let error = read(property).unwrap_err();
        assert!(
            error.contains("are for strings") || error.contains("are for arrays"),
            "{property}: {error}"
        );
    }
    // A string's length counts its characters; an array's item count its
    // items, and an array's strings their characters.
    let schema = read(
        r#"{"type":"array","items":{"type":"string","maxLength":2},"minItems":1,"maxItems":2}"#,
    )
    .unwrap();
    let args = |value: Value| json!({"p": value}).as_object().unwrap().clone();
    assert_eq!(validate(&schema, &args(json!(["ab", "c"]))), Ok(()));
    for refused in [json!([]), json!(["a", "b", "c"]), json!(["abc"])] {
        let message = validate(&schema, &args(refused.clone())).unwrap_err();
        assert!(message.contains("1 to 2 long"), "{refused}: {message}");
    }
    let schema = read(r#"{"type":"string","minLength":2,"maxLength":3}"#).unwrap();
    assert_eq!(validate(&schema, &args(json!("abc"))), Ok(()));
    assert!(validate(&schema, &args(json!("a"))).is_err());
}

/// Each integer property in `schema`, an input schema, and in the objects
/// an array of its holds: its name and its definition.
fn integers_in(schema: &Value) -> Vec<(String, Value)> {
    let mut found = Vec::new();
    for (name, property) in schema["properties"].as_object().unwrap() {
        if property["type"] == "integer" {
            found.push((name.clone(), property.clone()));
        }
        let items = &property["items"];
        if items["type"] == "integer" {
            found.push((format!("{name}[]"), items.clone()));
        }
        if items["type"] == "object" {
            for (inner, value) in integers_in(items) {
                found.push((format!("{name}[].{inner}"), value));
            }
        }
    }
    found
}

#[test]
fn p5_mcp_06_every_integer_a_tool_takes_has_bounds_its_verb_takes() {
    // 2^53 - 1: up to it a JSON number holds every integer exactly, so
    // a bound compares exactly and a value within it converts exactly.
    let exact = 9_007_199_254_740_991_i64;
    let mut checked = 0;
    for tool in shipped() {
        let schema: Value = serde_json::from_str(tool.input_schema()).unwrap();
        for (name, property) in integers_in(&schema) {
            let at = format!("{} {name}", tool.name());
            let bound = |key: &str| {
                property[key]
                    .as_i64()
                    .unwrap_or_else(|| panic!("{at} has no integer {key}"))
            };
            let (lo, hi) = (bound("minimum"), bound("maximum"));
            assert!(-exact <= lo && lo <= hi && hi <= exact, "{at}: {lo}..{hi}");
            // A depth is the verbs' `--depth`, a u32.
            if name == "depth" {
                assert_eq!(hi, i64::from(u32::MAX), "{at}");
            }
            checked += 1;
        }
    }
    // limit five times, examples, depth twice, expect_bytes.
    assert_eq!(checked, 9);
    // Past its maximum, a depth is the schema's refusal, never the verb's.
    let setup = Setup::new();
    // top lists from depth 1; diff's depth is not a list's.
    for (tool, least) in [("duscope_top", 1), ("duscope_diff", 0)] {
        let mut arguments = json!({"path": setup.root(), "depth": 4_294_967_296_u64});
        if tool == "duscope_diff" {
            arguments["old"] = json!("latest");
            arguments["new"] = json!("latest");
        }
        let refusal = shipped_call(&setup, tool, &arguments).unwrap_err();
        assert_eq!(refusal.code, "usage", "{tool}: {refusal}");
        assert!(
            refusal.message.contains(&format!(
                "depth must be an integer from {least} to 4294967295"
            )),
            "{tool}: {refusal}"
        );
        assert!(refusal.hint.contains(tool), "{tool}: {refusal}");
    }
}

#[test]
fn p5_mcp_06_no_tool_declares_an_output_schema() {
    let listed = serde_json::to_value(shipped_registry().list()).unwrap();
    for tool in listed.as_array().unwrap() {
        assert!(tool.get("outputSchema").is_none(), "{tool}");
    }
    // Nor do the published files promise one.
    let schemas = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    for entry in std::fs::read_dir(schemas.join("mcp")).unwrap() {
        let name = entry.unwrap().file_name();
        let name = name.to_str().unwrap();
        assert!(!name.contains("output"), "{name}");
    }
    for file in ["mcp/MAPPING.md", "README.md"] {
        let text = std::fs::read_to_string(schemas.join(file)).unwrap();
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(!words.contains(".output.json"), "{file}");
        assert!(words.contains("declares no output schema"), "{file}");
    }
}

#[test]
fn p5_mcp_06_a_tool_declares_no_larger_size_than_claude_code_takes() {
    let declared = |max_chars: usize| {
        let mut registry = Registry::new(max_chars, false);
        registry.register(Box::new(fake("t"))).unwrap();
        let listed = serde_json::to_value(registry.list()).unwrap();
        listed[0]["_meta"]
            .get("anthropic/maxResultSizeChars")
            .cloned()
    };
    assert_eq!(MAX_RESULT_CHARS, 500_000);
    assert_eq!(declared(24_000), Some(json!(24_000)));
    assert_eq!(declared(500_000), Some(json!(500_000)));
    assert_eq!(declared(500_001), Some(json!(500_000)));
    assert_eq!(declared(usize::MAX), Some(json!(500_000)));
    assert_eq!(declared(0), None);
}

#[test]
fn p5_mcp_06_a_call_without_a_path_under_nested_roots_reads_the_outer_root() {
    let env = TestEnv::new();
    let outer = env.work_dir().canonicalize().unwrap();
    let inner = outer.join("sub");
    std::fs::create_dir_all(&inner).unwrap();
    let setup = Setup {
        roots: Roots::new([&inner, &outer]).unwrap(),
        env,
    };
    for (tool, arguments) in [
        ("duscope_summary", json!({})),
        ("duscope_top", json!({})),
        ("duscope_explain", json!({})),
        ("duscope_scan", json!({})),
    ] {
        let ran = shipped_call(&setup, tool, &arguments)
            .unwrap_or_else(|refusal| panic!("{tool}: {refusal}"));
        assert_eq!(
            ran.args.last(),
            Some(&OsString::from(&outer)),
            "{tool}: {ran:?}"
        );
    }
}

/// The list tools' `fields` holds at most 64 names, as the server reads
/// an array's bound: the schema says so, and a call that sends 65 is
/// refused before its verb runs, where one that sends 64 runs it.
#[test]
fn p5_core_24a_the_list_tools_take_at_most_64_fields() {
    let setup = Setup::new();
    let root = setup.root();
    let fields = |n: usize| json!(vec!["path"; n]);
    for name in [
        "duscope_top",
        "duscope_stale",
        "duscope_by_type",
        "duscope_caches",
    ] {
        let tool = shipped()
            .into_iter()
            .find(|tool| tool.name() == name)
            .unwrap();
        let schema: Value = serde_json::from_str(tool.input_schema()).unwrap();
        assert_eq!(schema["properties"]["fields"]["maxItems"], 64, "{name}");
        let refusal = shipped_call(&setup, name, &json!({"path": root, "fields": fields(65)}))
            .expect_err(name);
        assert_eq!(refusal.code, "usage", "{name}: {refusal}");
        assert!(
            refusal.message.contains("at most 64 long"),
            "{name}: {refusal}"
        );
        shipped_call(&setup, name, &json!({"path": root, "fields": fields(64)}))
            .unwrap_or_else(|refusal| panic!("{name}: {refusal}"));
    }
}

/// Saves under the index directory of `setup` a scan of its root, one
/// file, whose id is salted with `salt`; and a copy of it whose id starts
/// with the same four digits, which no one scan of the two answers: its
/// id, and those four digits.
fn saved_twice(setup: &Setup, salt: u8) -> (String, String) {
    use duscope_core::arena::Arena;
    use duscope_core::index::{IndexWriter, ScanId, ScanMeta, index_path};
    use duscope_core::rollup::roll_up;
    use duscope_walk::{Attrs, MemProvider, WalkOptions, walk_with};

    let root = setup.roots.paths()[0].clone();
    let mut tree = MemProvider::new(&root);
    tree.file("file", 1);
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, tree.root_path(), &WalkOptions::default(), |e| {
        arena.push(e).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let bytes = root.as_os_str().as_encoded_bytes().to_vec();
    let meta = ScanMeta {
        scan_id: ScanId::new(&bytes, 1, [salt; 8]),
        root: bytes.clone(),
        root_as_given: bytes,
        started_at: 1,
        finished_at: 2,
        options: "{}".to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 1,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    };
    let dir = setup.env.index_dir();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    let id = meta.scan_id.to_string();
    let prefix = id[..4].to_owned();
    let tail = if id[4..].starts_with('f') {
        "eeeeeeee"
    } else {
        "ffffffff"
    };
    let other = ScanId::parse(&format!("{prefix}{tail}")).unwrap();
    std::fs::copy(index_path(&dir, &meta.scan_id), index_path(&dir, &other)).unwrap();
    (id, prefix)
}

/// A scan argument a tool refuses is named in the refusal: an index file's
/// path, and a prefix two saved scans share, in `duscope_diff`'s `old` and
/// `new` and in `duscope_top`'s `scan_id`.
#[test]
fn p5_core_24a_a_refused_scan_argument_is_named() {
    let setup = Setup::new();
    let (id, prefix) = saved_twice(&setup, 7);
    let root = setup.root();
    let file = "/elsewhere/scans/0123456789ab.db";
    for (tool, name, other) in [
        ("duscope_diff", "old", Some(("new", id.as_str()))),
        ("duscope_diff", "new", Some(("old", id.as_str()))),
        ("duscope_top", "scan_id", None),
    ] {
        let call = |given: &str| {
            let mut arguments = json!({"path": root});
            arguments[name] = json!(given);
            if let Some((other, id)) = other {
                arguments[other] = json!(id);
            }
            shipped_call(&setup, tool, &arguments).expect_err(given)
        };
        let refused = call(file);
        assert_eq!(refused.code, "refused_path", "{tool} {name}: {refused}");
        assert!(
            refused
                .message
                .starts_with(&format!("{name} {file} is neither latest nor a scan id:")),
            "{tool} {name}: {refused}"
        );
        let shared = call(&prefix);
        assert_eq!(shared.code, "usage", "{tool} {name}: {shared}");
        assert_eq!(
            shared.message,
            format!("{name} {prefix:?} starts the ids of 2 saved scans"),
            "{tool} {name}"
        );
    }
}
