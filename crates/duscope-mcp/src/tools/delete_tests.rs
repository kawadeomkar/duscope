//! P5-MCP-01: `duscope_delete` as the registry sees it: the arguments its
//! schema takes, the command line they make, and what it refuses before its
//! verb runs. That the verb acts as asked, and what a client receives, are
//! the conformance suite's (`tests/conformance.rs`).

use std::path::Path;

use duscope_core::handle::{Handle, HandlePayload, Key};
use duscope_testkit::TestEnv;
use serde_json::json;

use super::scan_group_tests::command_line;
use super::*;

/// A handle, signed with the key in `index_dir`, of `path`, good for a
/// quarter of an hour.
fn handle_of(index_dir: &Path, path: &Path) -> String {
    let key = Key::open(index_dir).unwrap();
    let meta = std::fs::symlink_metadata(path).ok();
    let payload = HandlePayload {
        path: path.as_os_str().as_encoded_bytes().to_vec(),
        dev: meta.as_ref().map_or(0, std::os::unix::fs::MetadataExt::dev),
        ino: meta.as_ref().map_or(0, std::os::unix::fs::MetadataExt::ino),
        allocated: 4096,
        scan_id: "3f9a0c1d2e4b".to_owned(),
        expires_at: duscope_core::query::clock::now() + duscope_core::handle::LIFETIME_NS,
    };
    Handle::issue(&key, &payload)
}

/// The tool's schema, read as the registry reads it.
fn delete_schema() -> Schema {
    let tool = shipped()
        .into_iter()
        .find(|t| t.name() == "duscope_delete")
        .unwrap();
    Schema::read(&serde_json::from_str(tool.input_schema()).unwrap()).unwrap()
}

/// The first argument refused, or `None`.
fn checked(arguments: &Value) -> Option<String> {
    delete_schema()
        .check("duscope_delete", arguments.as_object().unwrap())
        .err()
        .map(|refusal| {
            assert_eq!(refusal.code, "usage", "{refusal}");
            refusal.message
        })
}

#[test]
fn p5_mcp_01_handle_and_expect_bytes_are_mandatory_on_every_item() {
    let good = json!({"path": "/x", "handle": "aA0-_", "expect_bytes": 10});
    assert_eq!(checked(&json!({"items": [good]})), None);
    assert_eq!(
        checked(&json!({"items": [good, good], "dry_run": false})),
        None
    );
    // No items, no handle, or no expectation: refused before anything runs.
    // Each item names its path, so that its one defect is what refuses it.
    assert!(checked(&json!({})).unwrap().contains("items is required"));
    for items in [
        json!([]),
        json!([{"path": "/x", "expect_bytes": 1}]),
        json!([{"path": "/x", "handle": "x"}]),
        json!([{"path": "/x", "handle": "x", "expect_bytes": -1}]),
        json!([{"path": "/x", "handle": "x", "expect_bytes": 1.5}]),
        json!([{"path": "/x", "handle": "not base64!", "expect_bytes": 1}]),
        json!([{"path": "/x", "handle": "", "expect_bytes": 1}]),
        // No way to say anything but the Trash.
        json!([{"path": "/x", "handle": "x", "expect_bytes": 1, "permanent": true}]),
        // A path is no handle.
        json!([{"path": "/x", "expect_bytes": 1}]),
        json!(["x"]),
    ] {
        assert!(
            checked(&json!({ "items": items }))
                .unwrap_or_else(|| panic!("{items}"))
                .contains("the argument items must be"),
            "{items}"
        );
    }
    let many = vec![good.clone(); 101];
    assert!(
        checked(&json!({ "items": many }))
            .unwrap()
            .contains("items")
    );
    for bad in ["yes", "1"] {
        assert!(
            checked(&json!({"items": [good], "dry_run": bad})).is_some(),
            "{bad}"
        );
    }
    assert!(
        checked(&json!({"items": [good], "permanent": true}))
            .unwrap()
            .contains("unknown argument permanent")
    );
}

#[test]
fn p5_mcp_01_each_item_becomes_a_handle_and_its_expected_bytes() {
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap();
    std::fs::write(root.join("one.bin"), b"1").unwrap();
    std::fs::write(root.join("two.bin"), b"2").unwrap();
    let index_dir = env.index_dir();
    let one = handle_of(&index_dir, &root.join("one.bin"));
    let two = handle_of(&index_dir, &root.join("two.bin"));
    let line = |arguments: &Value| -> Vec<String> {
        command_line("duscope_delete", arguments, &root, &index_dir)
    };
    let items = json!([
        {"path": root.join("one.bin"), "handle": one, "expect_bytes": 4096},
        {"path": root.join("two.bin"), "handle": two, "expect_bytes": 8192},
    ]);
    let from = |h: &str| format!("--from={h}");
    let expect = |n: u64| format!("--expect-item-bytes={n}");
    // A dry run by default, which only --yes ends; never --permanent.
    for arguments in [
        json!({ "items": items }),
        json!({"items": items, "dry_run": true}),
    ] {
        assert_eq!(
            line(&arguments),
            [
                "clean".to_owned(),
                from(&one),
                expect(4096),
                from(&two),
                expect(8192),
                "--dry-run".to_owned(),
            ]
        );
    }
    let moved = line(&json!({"items": items, "dry_run": false}));
    assert_eq!(moved.last().unwrap(), "--yes");
    assert!(
        !moved.iter().any(|arg| arg.contains("permanent")),
        "{moved:?}"
    );
    assert!(!moved.iter().any(|arg| arg == "--dry-run"), "{moved:?}");
    // A handle is verified before the command line is made, so one that
    // reads like a flag is refused as the handle it is not.
    let refusal = invocation_refusal(
        &json!({"items": [{"path": "/x", "handle": "--permanent", "expect_bytes": 1}]}),
        &root,
        &index_dir,
    );
    assert_eq!(refusal.code, "handle_invalid", "{refusal}");
}

/// The refusal `duscope_delete` answers `arguments` with.
fn invocation_refusal(arguments: &Value, root: &Path, index_dir: &Path) -> Refusal {
    let roots = Roots::new([root]).unwrap();
    let context = Context {
        roots: &roots,
        index_dir,
    };
    shipped()
        .into_iter()
        .find(|t| t.name() == "duscope_delete")
        .unwrap()
        .invocation(arguments.as_object().unwrap(), &context)
        .unwrap_err()
}

#[test]
fn p5_mcp_01_a_handle_must_verify_and_its_path_lie_under_the_roots() {
    let env = TestEnv::new();
    let base = env.tmp_dir().canonicalize().unwrap();
    let root = base.join("root");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/in.bin"), b"x").unwrap();
    std::fs::write(base.join("out.bin"), b"x").unwrap();
    let index_dir = env.index_dir();
    let call = |handle: &str| {
        // Each item names the path its handle names.
        let key = Key::open(&index_dir).unwrap();
        let path = Handle::verify(&key, handle, duscope_core::query::clock::now())
            .map_or_else(|_| "/".to_owned(), |p| String::from_utf8(p.path).unwrap());
        json!({"items": [{"path": path, "handle": handle, "expect_bytes": 1}]})
    };
    let refused = |handle: &str| invocation_refusal(&call(handle), &root, &index_dir);

    // A path outside the roots, from a handle this server's key signed.
    let out = handle_of(&index_dir, &base.join("out.bin"));
    assert_eq!(refused(&out).code, "refused_path");
    // A root itself, though it lies under the scan's root.
    let at_root = handle_of(&index_dir, &root);
    let refusal = refused(&at_root);
    assert_eq!(refusal.code, "refused_path", "{refusal}");
    assert!(refusal.message.contains("one of the roots"), "{refusal}");

    // A link inside a root that leads out is judged where it lies: inside
    // the roots, so the handle passes; `clean`'s plan then refuses the link.
    std::os::unix::fs::symlink(base.join("out.bin"), root.join("out-link")).unwrap();
    let link = handle_of(&index_dir, &root.join("out-link"));
    assert!(
        command_line("duscope_delete", &call(&link), &root, &index_dir)
            .iter()
            .any(|arg| arg == "--dry-run")
    );
    // A link outside that leads in is outside: the handle's own path counts.
    std::os::unix::fs::symlink(root.join("sub/in.bin"), base.join("in-link")).unwrap();
    let refusal = refused(&handle_of(&index_dir, &base.join("in-link")));
    assert_eq!(refusal.code, "refused_path", "{refusal}");

    // Inside the roots, a handle another key signed: not one of this
    // server's handles, whatever it names.
    let other_key = Key::from_bytes([9; 32]);
    let forged = Handle::issue(
        &other_key,
        &HandlePayload {
            path: root
                .join("sub/in.bin")
                .as_os_str()
                .as_encoded_bytes()
                .to_vec(),
            dev: 1,
            ino: 1,
            allocated: 1,
            scan_id: String::new(),
            expires_at: duscope_core::query::clock::now() + duscope_core::handle::LIFETIME_NS,
        },
    );
    assert_eq!(refused(&forged).code, "handle_invalid");
    assert!(
        refused(&forged).hint.contains("duscope_explain"),
        "{}",
        refused(&forged)
    );

    // One past its expiry.
    let key = Key::open(&index_dir).unwrap();
    let expired = Handle::issue(
        &key,
        &HandlePayload {
            path: root
                .join("sub/in.bin")
                .as_os_str()
                .as_encoded_bytes()
                .to_vec(),
            dev: 1,
            ino: 1,
            allocated: 1,
            scan_id: String::new(),
            expires_at: 1,
        },
    );
    let refusal = refused(&expired);
    assert_eq!(refusal.code, "handle_expired", "{refusal}");
    assert!(refusal.hint.contains("duscope_explain"), "{refusal}");
}

#[test]
fn p5_mcp_01_a_schema_may_hold_objects_only_as_an_arrays_items() {
    let read = |text: &str| Schema::read(&serde_json::from_str(text).unwrap());
    // As an array's items, an object is checked as the arguments are.
    let items = read(
        r#"{"type":"object","properties":{"xs":{"type":"array","items":{
            "type":"object",
            "properties":{"a":{"type":"integer"},"b":{"type":"string"}},
            "required":["a"],"additionalProperties":false
        }}},"additionalProperties":false}"#,
    )
    .unwrap();
    let args = |value: Value| value.as_object().unwrap().clone();
    assert!(validate(&items, &args(json!({"xs": [{"a": 1, "b": "x"}]}))).is_ok());
    let message = validate(&items, &args(json!({"xs": [{"b": "x"}]}))).unwrap_err();
    assert!(message.contains("an object with"), "{message}");
    assert!(validate(&items, &args(json!({"xs": [{"a": 1, "c": 1}]}))).is_err());
    assert!(validate(&items, &args(json!({"xs": [1]}))).is_err());
    // Anywhere else an object is refused at registration, as is anything a
    // property could not be checked with.
    assert!(
        read(
            r#"{"type":"object","properties":{"o":{"type":"object","properties":{},
                "additionalProperties":false}},"additionalProperties":false}"#
        )
        .unwrap_err()
        .contains("only as an array's items")
    );
    assert!(
        read(
            r#"{"type":"object","properties":{"xs":{"type":"array","items":{"type":"object",
                "properties":{"o":{"type":"array","items":{"type":"string"}}},
                "additionalProperties":false}}},"additionalProperties":false}"#
        )
        .unwrap_err()
        .contains("plain values")
    );
    assert!(
        read(
            r#"{"type":"object","properties":{"s":{"type":"string","minItems":1}},
                "additionalProperties":false}"#
        )
        .unwrap_err()
        .contains("minItems and maxItems are for arrays")
    );
    // An array's item count is checked.
    let counted = read(
        r#"{"type":"object","properties":{"xs":{"type":"array","minItems":1,"maxItems":2,
            "items":{"type":"string"}}},"additionalProperties":false}"#,
    )
    .unwrap();
    assert!(validate(&counted, &args(json!({"xs": ["a"]}))).is_ok());
    let message = validate(&counted, &args(json!({"xs": []}))).unwrap_err();
    assert!(message.contains("1 to 2 long"), "{message}");
    assert!(validate(&counted, &args(json!({"xs": ["a", "b", "c"]}))).is_err());
}

#[test]
fn p5_mcp_01_the_tool_says_it_may_delete_and_needs_a_person() {
    let mut registry = Registry::new(24_000, true);
    for tool in shipped() {
        registry.register(tool).unwrap();
    }
    let listed = serde_json::to_value(registry.list()).unwrap();
    let delete = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "duscope_delete")
        .unwrap();
    assert_eq!(delete["annotations"]["destructiveHint"], true);
    assert_eq!(delete["annotations"]["readOnlyHint"], false);
    assert_eq!(delete["annotations"]["idempotentHint"], false);
    assert_eq!(delete["annotations"]["openWorldHint"], false);
    assert_eq!(delete["_meta"]["anthropic/requiresUserInteraction"], true);
    // Its neighbours stay read-only, and the list stays sorted.
    let names: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.is_sorted(), "{names:?}");
    for tool in listed.as_array().unwrap() {
        if tool["name"] != "duscope_delete" && tool["name"] != "duscope_scan" {
            assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
            assert_eq!(tool["annotations"]["destructiveHint"], false, "{tool}");
        }
    }
}

#[test]
fn p5_mcp_01_an_item_without_its_bytes_is_refused_never_taken_as_0() {
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap();
    std::fs::write(root.join("one.bin"), b"1").unwrap();
    let index_dir = env.index_dir();
    let handle = handle_of(&index_dir, &root.join("one.bin"));
    // Past the schema, which requires it, the tool still never makes up a
    // figure: no expect_bytes, or one that is no count of bytes, is refused
    // before the command line exists.
    for item in [
        json!({"handle": handle}),
        json!({"handle": handle, "expect_bytes": null}),
        json!({"handle": handle, "expect_bytes": -1}),
        json!({"handle": handle, "expect_bytes": "4096"}),
    ] {
        let refusal = invocation_refusal(
            &json!({"items": [item], "dry_run": false}),
            &root,
            &index_dir,
        );
        assert_eq!(refusal.code, "usage", "{item}: {refusal}");
        assert!(refusal.message.contains("expect_bytes"), "{refusal}");
    }
}

// P5-MCP-03: each item names its path, the handle's own, which the dry
// run's text names back, and which sends the agent to the person.

/// The item of `path` as `duscope_explain` gives it: the path as printed and
/// its handle, signed with the key in `index_dir`.
fn named_item(index_dir: &Path, path: &Path) -> Value {
    json!({
        "path": path.to_str().unwrap(),
        "handle": handle_of(index_dir, path),
        "expect_bytes": 4096,
    })
}

#[test]
fn p5_mcp_03_every_item_names_its_path_of_at_most_4096_characters() {
    let item = |path: Value| json!({"path": path, "handle": "aA0-_", "expect_bytes": 10});
    assert_eq!(checked(&json!({"items": [item(json!("/x"))]})), None);
    // maxLength counts characters: 4,096 of two bytes each pass it, and the
    // check against the handle's path, byte for byte, is the bound.
    let wide = format!("/{}", "é".repeat(4_095));
    assert_eq!(checked(&json!({"items": [item(json!(wide))]})), None);
    for items in [
        json!([{"handle": "aA0-_", "expect_bytes": 10}]),
        json!([item(json!(""))]),
        json!([item(json!(format!("/{}", "a".repeat(4_096))))]),
        json!([item(json!(7))]),
        json!([item(Value::Null)]),
    ] {
        assert!(
            checked(&json!({ "items": items }))
                .unwrap_or_else(|| panic!("{items}"))
                .contains("the argument items must be"),
            "{items}"
        );
    }
}

#[test]
fn p5_mcp_03_an_item_whose_path_is_not_its_handles_is_refused_by_its_place() {
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("dir")).unwrap();
    std::fs::write(root.join("one.bin"), b"1").unwrap();
    std::fs::write(root.join("dir/two.bin"), b"2").unwrap();
    let index_dir = env.index_dir();
    let one = named_item(&index_dir, &root.join("one.bin"));
    let dir = named_item(&index_dir, &root.join("dir"));
    // Each item's own path, byte for byte: the command line it always was.
    let line = command_line(
        "duscope_delete",
        &json!({"items": [one, dir]}),
        &root,
        &index_dir,
    );
    assert_eq!(line.len(), 6, "{line:?}");
    assert_eq!(line.last().unwrap(), "--dry-run");
    let spelled = |text: &str| format!("{}/{text}", root.display());
    let name = root.file_name().unwrap().to_str().unwrap();
    for sent in [
        // Another entry, in the roots and the scan.
        spelled("dir/two.bin"),
        spelled("one.bin"),
        // The same entry, spelled otherwise.
        spelled("DIR"),
        spelled("dir/"),
        spelled("dir/."),
        format!("{}/../{name}/dir", root.display()),
        "dir".to_owned(),
    ] {
        let mut wrong = dir.clone();
        wrong["path"] = json!(sent);
        for dry_run in [true, false] {
            let refusal = invocation_refusal(
                &json!({"items": [one, wrong], "dry_run": dry_run}),
                &root,
                &index_dir,
            );
            assert_eq!(refusal.code, "usage", "{sent}: {refusal}");
            assert!(
                refusal.message.starts_with(&format!(
                    "items[1].path {sent:?} is not the path its handle"
                )),
                "{refusal}"
            );
            assert!(refusal.hint.contains("duscope_explain"), "{refusal}");
        }
    }
}

#[test]
fn p5_mcp_03_a_handle_to_a_path_that_is_not_utf8_is_left_to_a_terminal() {
    use std::os::unix::ffi::OsStrExt;
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap();
    let index_dir = env.index_dir();
    // Named only, as macOS volumes hold no such name: the roots read the
    // last component as written.
    let path = root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.bin"));
    let sent = path.to_string_lossy().into_owned();
    let item = json!({"path": sent, "handle": handle_of(&index_dir, &path), "expect_bytes": 1});
    let refusal = invocation_refusal(&json!({ "items": [item] }), &root, &index_dir);
    assert_eq!(refusal.code, "refused_path", "{refusal}");
    assert!(
        refusal
            .message
            .starts_with(&format!("items[0].path {sent:?} ")),
        "{refusal}"
    );
    assert!(refusal.message.contains("not UTF-8"), "{refusal}");
    assert!(
        refusal.hint.contains("duscope clean") && refusal.hint.contains("duscope view"),
        "{refusal}"
    );
}

/// What a client receives for a `duscope_delete` call of `paths` whose verb
/// wrote `envelope`, under `--max-chars` `max_chars`: the text block, and
/// the whole result's length as a client counts it.
fn delete_result(paths: &[String], envelope: &Value, max_chars: usize) -> (String, usize) {
    let env = TestEnv::new();
    let mut registry = Registry::new(max_chars, true);
    for tool in shipped() {
        registry.register(tool).unwrap();
    }
    let roots = Roots::new([env.work_dir()]).unwrap();
    let index_dir = env.index_dir();
    let context = Context {
        roots: &roots,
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
    let value = serde_json::to_value(&result).unwrap();
    let text = value["content"][0]["text"].as_str().unwrap().to_owned();
    let length = serde_json::to_string(&value)
        .unwrap()
        .encode_utf16()
        .count();
    (text, length)
}

/// A dry run's envelope, as `clean --dry-run --json` writes it, for `paths`
/// of 4 KiB each.
fn dry_run_envelope(paths: &[String]) -> Value {
    let items: Vec<Value> = paths
        .iter()
        .map(|path| {
            json!({"path": path, "kind": "file", "allocated_bytes": 4096, "frees_bytes": 4096,
                   "action": "trash", "reason": null, "outcome": null, "error": null})
        })
        .collect();
    let total = 4096 * paths.len();
    json!({
        "ok": true,
        "query": {"command": "clean", "paths": paths, "handle_count": paths.len(), "yes": false},
        "result": {
            "plan": {"items": items, "total_allocated_bytes": total,
                     "total_frees_bytes": total, "method": "trash",
                     "confirmation_required": true},
            "trashed_count": 0, "trashed_bytes": 0,
        },
        "warnings": [],
        "next": [],
    })
}

/// The stub a dry run's verb wrote in its envelope's place, past the budget.
fn spilled_envelope(rows: usize) -> Value {
    json!({
        "ok": true,
        "spilled": {"path": "/index/out/3f9a0c1d2e4b-mcp-clean-20260101T000000Z.json",
                    "rows": rows, "bytes": 812_345},
        "preview": [],
        "preview_truncated": true,
        "warnings": [],
    })
}

/// The words that send the agent to the person, the briefing's for `clean`.
const TO_THE_PERSON: &str = "Show the plan to the person. Only on their explicit yes";

#[test]
fn p5_mcp_03_a_dry_runs_text_names_its_paths_and_sends_the_agent_to_the_person() {
    let paths: Vec<String> = ["/r/a.bin", "/r/node_modules", "/r/thesis \"final\"\n.tex"]
        .iter()
        .map(|p| (*p).to_owned())
        .collect();
    for envelope in [dry_run_envelope(&paths), spilled_envelope(3)] {
        let (text, length) = delete_result(&paths, &envelope, 24_000);
        assert!(
            text.starts_with("Dry run: 3 items would move to the Trash"),
            "{text}"
        );
        // Each whole and in order, a quote and a line break escaped, and
        // the backslashes of those escapes shown doubled, as the text block
        // shows every backslash.
        let named = [
            r#""/r/a.bin""#,
            r#""/r/node_modules""#,
            r#""/r/thesis \\"final\\"\\n.tex""#,
        ];
        let at: Vec<usize> = named
            .iter()
            .map(|name| text.find(name).unwrap_or_else(|| panic!("{name}: {text}")))
            .collect();
        assert!(at.is_sorted(), "{text}");
        assert!(!text.contains("more"), "{text}");
        assert!(text.contains(TO_THE_PERSON), "{text}");
        assert!(text.contains("dry_run set to false"), "{text}");
        assert!(text.contains("nothing moved"), "{text}");
        assert!(length <= 24_000, "{length}");
    }
    // The plan's bytes where the envelope has them, the file where it is not.
    let (text, _) = delete_result(&paths, &dry_run_envelope(&paths), 24_000);
    assert!(text.contains("12288 bytes on disk"), "{text}");
    let (text, _) = delete_result(&paths, &spilled_envelope(3), 24_000);
    assert!(
        text.contains("/index/out/3f9a0c1d2e4b-mcp-clean-20260101T000000Z.json"),
        "{text}"
    );
    // One item, by its path.
    let one = vec!["/r/a.bin".to_owned()];
    let (text, _) = delete_result(&one, &dry_run_envelope(&one), 24_000);
    assert!(
        text.starts_with("Dry run: 1 item would move to the Trash"),
        "{text}"
    );
    assert!(text.contains(r#""/r/a.bin""#), "{text}");
}

#[test]
fn p5_mcp_03_a_dry_run_of_1000_items_names_the_first_within_the_limit() {
    let paths: Vec<String> = (0..1_000)
        .map(|n| format!("/Users/someone/projects/app-{n:04}/node_modules"))
        .collect();
    for envelope in [dry_run_envelope(&paths), spilled_envelope(1_000)] {
        let (text, length) = delete_result(&paths, &envelope, 24_000);
        assert!(
            fit::written(&text, Count::Utf16) <= TEXT_CHARS,
            "{}: {text}",
            fit::written(&text, Count::Utf16)
        );
        assert!(!text.ends_with('…'), "{text}");
        assert!(text.contains(TO_THE_PERSON), "{text}");
        // The first, whole and in order, at most ten, then how many more.
        let shown = paths
            .iter()
            .take_while(|path| text.contains(&format!("{path:?}")))
            .count();
        assert!((1..=10).contains(&shown), "{shown}: {text}");
        assert!(
            !text.contains(&format!("{:?}", paths[shown])),
            "{shown}: {text}"
        );
        assert!(
            text.contains(&format!(" and {} more", 1_000 - shown)),
            "{text}"
        );
        if envelope.get("spilled").is_some() {
            assert!(length <= 24_000, "{length}");
        }
    }
    // Paths too long to name in the text are left to the plan, and the
    // person is still asked.
    let long: Vec<String> = (0..1_000)
        .map(|n| format!("/{}/{n}", "d".repeat(4_000)))
        .collect();
    let (text, length) = delete_result(&long, &spilled_envelope(1_000), 24_000);
    assert!(fit::written(&text, Count::Utf16) <= TEXT_CHARS, "{text}");
    assert!(!text.contains("ddd"), "{text}");
    assert!(text.contains("too long to name here"), "{text}");
    assert!(text.contains(TO_THE_PERSON), "{text}");
    assert!(length <= 24_000, "{length}");
}

#[test]
fn p5_mcp_03_the_description_sends_the_agent_to_the_person() {
    let tool = shipped()
        .into_iter()
        .find(|t| t.name() == "duscope_delete")
        .unwrap();
    let description = tool.description();
    assert!(description.contains(TO_THE_PERSON), "{description}");
    assert!(description.contains("path"), "{description}");
    assert!(!description.contains("--"), "{description}");
}

#[test]
fn p5_mcp_03_a_refusals_reason_and_hint_fit_its_text_whatever_the_path() {
    use std::os::unix::ffi::OsStrExt;
    // A path whose quoted form would pass the text block's 600 characters,
    // or whose escapes take it there, is shown by its start and its end:
    // the reason and the hint are never cut from what the agent reads.
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap();
    std::fs::write(root.join("one.bin"), b"1").unwrap();
    let index_dir = env.index_dir();
    let named = handle_of(&index_dir, &root.join("one.bin"));
    let not_utf8 = handle_of(
        &index_dir,
        &root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.bin")),
    );
    let fillers = ["a".repeat(4_000), "\u{1}".repeat(1_000), "😀".repeat(1_900)];
    for filler in &fillers {
        let sent = format!("{}/{filler}/end.bin", root.display());
        let quoted = format!("{sent:?}");
        let start: String = quoted.chars().take(12).collect();
        for (handle, reason, hint) in [
            (&named, "is not the path its handle names", "byte for byte"),
            (&not_utf8, "is not UTF-8", "duscope view"),
        ] {
            let item = json!({"path": sent, "handle": handle, "expect_bytes": 1});
            let refusal = invocation_refusal(&json!({ "items": [item] }), &root, &index_dir);
            let text = error_text(&json!({
                "error": {"message": refusal.message, "hint": refusal.hint}
            }));
            assert!(fit::written(&text, Count::Utf16) <= TEXT_CHARS, "{text}");
            assert_eq!(shortened(text.clone(), TEXT_CHARS), text);
            assert!(
                text.starts_with(&format!("items[0].path {start}")),
                "{text}"
            );
            assert!(text.contains("end.bin\" "), "{text}");
            assert!(text.contains(reason), "{text}");
            assert!(refusal.hint.contains(hint), "{refusal}");
            assert!(text.ends_with(&refusal.hint), "{text}");
        }
    }
    // A path that fits is quoted whole, as sent.
    let sent = format!("{}/two.bin", root.display());
    let item = json!({"path": sent, "handle": named, "expect_bytes": 1});
    let refusal = invocation_refusal(&json!({ "items": [item] }), &root, &index_dir);
    assert!(
        refusal
            .message
            .starts_with(&format!("items[0].path {sent:?} is not")),
        "{refusal}"
    );
}
