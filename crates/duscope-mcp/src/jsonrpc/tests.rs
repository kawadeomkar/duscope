//! P5-SEC-14: a line is read as the client sent it, every key of every
//! object a key, whatever it spells.

use std::fmt::Write as _;

use serde_json::{Value, json};

use super::*;

/// The key `serde_json`'s own `Value` reader reads, in this build, as the JSON
/// text in its string when it is an object's first key.
const KEY: &str = "$serde_json::private::RawValue";

/// The params of the request `line` is.
fn params(line: &str) -> Map<String, Value> {
    match parse(line.as_bytes()) {
        Ok(Incoming::Request(request)) => request.params.unwrap(),
        other => panic!("not a request with params: {other:?}: {line}"),
    }
}

/// A `tools/call` request whose `arguments` are `arguments`, as JSON text.
fn call(arguments: &Value) -> String {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "duscope_delete", "arguments": arguments}})
    .to_string()
}

/// How deep `value` nests: 0 for a scalar.
fn depth(value: &Value) -> usize {
    match value {
        Value::Array(values) => 1 + values.iter().map(depth).max().unwrap_or(0),
        Value::Object(members) => 1 + members.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// The premise of the tests below: `serde_json`'s `Value` reader, as this
/// workspace builds it, gives `KEY` a meaning. If this fails, the key or the
/// features changed, and the tests below no longer test anything.
#[test]
fn p5_sec_14_serde_json_s_value_gives_the_key_a_meaning_in_this_build() {
    let text = json!({"path": {KEY: "\"/b\""}}).to_string();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value, json!({"path": "/b"}));
}

#[test]
fn p5_sec_14_a_key_serde_json_gives_a_meaning_to_is_read_as_a_key() {
    let item = json!({"handle": "h", "expect_bytes": 3}).to_string();
    let cases = [
        json!({"items": [{KEY: item}]}),
        json!({"items": [{"handle": "h", "expect_bytes": 3}], "dry_run": {KEY: "false"}}),
        json!({"path": {KEY: "\"/b\""}}),
        json!({KEY: "{\"path\":\"/b\"}"}),
        json!({"deep": [[{"deeper": {KEY: "[1]"}}]]}),
    ];
    for arguments in cases {
        let read = params(&call(&arguments));
        assert_eq!(read["arguments"], arguments, "{arguments}");
    }
}

#[test]
fn p5_sec_14_the_key_spelled_in_escapes_is_read_as_a_key() {
    let escaped = KEY.chars().fold(String::new(), |mut escaped, c| {
        write!(escaped, "\\u{:04x}", u32::from(c)).unwrap();
        escaped
    });
    let line = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"duscope_delete","arguments":{{"dry_run":{{"{escaped}":"false"}}}}}}}}"#
    );
    assert_eq!(
        params(&line)["arguments"],
        json!({"dry_run": {KEY: "false"}})
    );
    // The same spelling, read by `Value`, is the boolean: the key is
    // compared once decoded.
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["params"]["arguments"]["dry_run"], json!(false));
}

#[test]
fn p5_sec_14_params_held_in_the_key_are_read_as_sent() {
    let inner = json!({"name": "duscope_summary", "arguments": {"path": "/b"}}).to_string();
    let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {KEY: inner}})
        .to_string();
    let read = params(&line);
    assert_eq!(Value::Object(read), json!({KEY: inner}));
}

/// The key in each part of a message the server reads other than a
/// request's params: a request's or a response's id, `jsonrpc` and `method`,
/// a request's `_meta` and a notification's params, held whole or as one
/// member's value. Each is read as sent: an id held in the key is no id,
/// `jsonrpc` and `method` held in it are no strings, and `_meta` held in it
/// names no progress token and no protocol version. (A tool's name and
/// `initialize`'s `protocolVersion`, in a request's params, are sent through
/// the binary: `tests/read_as_sent.rs`.)
#[test]
fn p5_sec_14_the_key_in_an_id_meta_or_notification_is_read_as_a_key() {
    let held = |text: &str| json!({KEY: text});
    let no_id: Result<Incoming, Rejection> = Err(Rejection {
        id: None,
        error: RpcError::invalid_request("id must be a string or an integer"),
    });
    let refused = |message: &str| -> Result<Incoming, Rejection> {
        Err(Rejection {
            id: Some(Id::Number(1u64.into())),
            error: RpcError::invalid_request(message),
        })
    };
    let call = |meta: Value| -> (Value, Result<Incoming, Rejection>) {
        let params = json!({"_meta": meta, "name": "x"});
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
        let read = Incoming::Request(Request {
            id: Id::Number(1u64.into()),
            method: "tools/call".to_owned(),
            params: params.as_object().cloned(),
        });
        (message, Ok(read))
    };
    let cancel = |params: Value| -> (Value, Result<Incoming, Rejection>) {
        let message =
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": params});
        let read = Incoming::Notification(Notification {
            method: "notifications/cancelled".to_owned(),
            params: params.as_object().cloned(),
        });
        (message, Ok(read))
    };
    let meta = json!({
        "progressToken": "t",
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    })
    .to_string();
    let cases = [
        // A request's id held in the key is neither a string nor an integer.
        (
            json!({"jsonrpc": "2.0", "id": held("3"), "method": "ping"}),
            no_id.clone(),
        ),
        (
            json!({"jsonrpc": "2.0", "id": held(r#""a""#), "method": "ping"}),
            no_id,
        ),
        // `jsonrpc` and `method` held in the key are no strings: refused,
        // with the id.
        (
            json!({"jsonrpc": held(r#""2.0""#), "id": 1, "method": "ping"}),
            refused(r#"jsonrpc must be "2.0""#),
        ),
        (
            json!({"jsonrpc": "2.0", "id": 1, "method": held(r#""ping""#)}),
            refused("method must be a string"),
        ),
        // A request's `_meta`.
        call(held(meta.as_str())),
        call(json!({"progressToken": held(r#""t""#)})),
        // A notification's params.
        cancel(held(r#"{"requestId":2}"#)),
        cancel(json!({"requestId": held("2"), "reason": held(r#""r""#)})),
        // A response's id held in the key is no id.
        (
            json!({"jsonrpc": "2.0", "id": held("3"), "result": {}}),
            Ok(Incoming::Response(None)),
        ),
    ];
    for (message, expected) in cases {
        let line = message.to_string();
        let read = parse(line.as_bytes());
        assert_eq!(read, expected, "{line}");
        // What the server takes from a request's `_meta`.
        if let Ok(Incoming::Request(request)) = read {
            let params = request.params.as_ref();
            assert_eq!(crate::progress::token(params), None, "{line}");
            assert!(crate::discover::request_version(params).is_none(), "{line}");
        }
    }
}

#[test]
fn p5_sec_14_a_message_held_in_the_key_is_refused_as_no_request() {
    let inner = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    let line = json!({KEY: inner}).to_string();
    let rejection = parse(line.as_bytes()).unwrap_err();
    assert_eq!(rejection.id, None);
    assert_eq!(rejection.error.code, INVALID_REQUEST, "{}", rejection.error);
}

#[test]
fn p5_sec_14_a_message_nests_no_deeper_than_serde_json_s_limit() {
    // 100 levels of arrays around the key, whose string holds 100 more:
    // read as written, the string stays a string.
    let open = "[".repeat(100);
    let close = "]".repeat(100);
    let inner = format!("{open}0{close}");
    let arguments = format!(r#"{{"a":{open}{}{close}}}"#, json!({KEY: inner}));
    let line = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"x","arguments":{arguments}}}}}"#
    );
    let read = params(&line);
    assert!(depth(&Value::Object(read.clone())) <= 128, "too deep");
    let wrapped = (0..100).fold(&read["arguments"]["a"], |value, _| &value[0]);
    assert_eq!(wrapped, &json!({KEY: inner}));
    // Past the limit, a line is not JSON the server reads, as before.
    let deep = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"m","params":{{"a":{}0{}}}}}"#,
        "[".repeat(127),
        "]".repeat(127)
    );
    let rejection = parse(deep.as_bytes()).unwrap_err();
    assert_eq!(rejection.error.code, PARSE_ERROR, "{}", rejection.error);
}

#[test]
fn p5_sec_14_any_other_value_reads_as_serde_json_s_value_reads_it() {
    // `Value` gives the key a meaning only as an object's first member.
    let second = format!(r#"{{"a":1,"{KEY}":"2"}}"#);
    let values: &[&str] = &[
        "null",
        "true",
        "false",
        "0",
        "-0",
        "1.5",
        "-1e300",
        "1e-300",
        "2.5E+3",
        "18446744073709551615",
        "18446744073709551616",
        "-9223372036854775808",
        "-9223372036854775809",
        r#""""#,
        r#""a\"b\\c\/d\b\f\n\r\t""#,
        r#""\u00e9\ud83d\ude00 é""#,
        "[]",
        "{}",
        "[1,[2,[3,{}]],null]",
        r#"{"a":1,"a":2}"#,
        r#"{"b":{"c":1,"c":{"d":[true]}},"a":[]}"#,
        r#"{"$bytes":"AA==","$serde_json::private::Number":"1"}"#,
        &second,
        r#"  { "spaced" : [ 1 , 2 ] }  "#,
    ];
    for value in values {
        let line = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"m","params":{{"v":{value}}}}}"#);
        let expected: Value = serde_json::from_str(value).unwrap();
        assert_eq!(params(&line)["v"], expected, "{value}");
    }
    let lines = [
        r#"{"jsonrpc":"2.0","id":1,"method":"m","params":{"v":1e400}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"m","params":{"v":"\ud800"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"m","params":{"v":[1,]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"m","params":{"v":tru}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"m","params":{"v":1}} x"#,
    ];
    for line in lines {
        let refused = parse(line.as_bytes()).unwrap_err();
        let error = serde_json::from_str::<Value>(line).unwrap_err();
        assert_eq!(refused.id, None, "{line}");
        assert_eq!(refused.error.code, PARSE_ERROR, "{line}");
        assert_eq!(
            refused.error.message,
            format!("parse error: {error}"),
            "{line}"
        );
    }
}

/// Whether `line` holds DEL or a C1 character as it is.
fn holds_del_or_c1(line: &[u8]) -> bool {
    line.contains(&0x7f)
        || line
            .windows(2)
            .any(|w| w[0] == 0xc2 && (0x80..=0x9f).contains(&w[1]))
}

/// P5-CORE-29: every line the server writes, a result (a value, or JSON
/// already written, as a tool's envelope is), an error and a notification,
/// carries DEL and C1 as `\u` escapes, and reads back as what was sent:
/// the id a client chose included.
#[test]
fn p5_core_29_every_line_writes_del_and_c1_as_u_escapes() {
    let name = "a\u{7f}\"\u{9b}2J\n\u{80}\u{9f}";
    let id = Id::String("r\u{85}".to_owned());
    let value = json!({"name": name, "n\u{9b}": [name]});
    let raw = serde_json::value::to_raw_value(&value).unwrap();
    assert!(holds_del_or_c1(raw.get().as_bytes()));
    let lines = [
        result_line(&id, &value).unwrap(),
        result_line(&id, &*raw).unwrap(),
        result_line(
            &id,
            &std::collections::BTreeMap::from([("structuredContent", &*raw)]),
        )
        .unwrap(),
        error_line(
            Some(&id),
            &RpcError::internal(name).with_data(value.clone()),
        )
        .unwrap(),
        notification_line("notifications/message", Some(&value)).unwrap(),
    ];
    for line in &lines {
        let text = String::from_utf8_lossy(line);
        assert!(!holds_del_or_c1(line), "{text}");
        assert!(
            text.contains("\\u007f") && text.contains("\\u009b"),
            "{text}"
        );
        // One line: its only newline its end.
        assert_eq!(
            line.iter().position(|&b| b == b'\n'),
            Some(line.len() - 1),
            "{text}"
        );
        let back: Value = serde_json::from_slice(line).unwrap();
        if back.get("id").is_some() {
            assert_eq!(back["id"], "r\u{85}", "{text}");
        }
    }
    let back = |at: usize| serde_json::from_slice::<Value>(&lines[at]).unwrap();
    assert_eq!(back(0)["result"], value);
    assert_eq!(back(1)["result"], value);
    assert_eq!(back(2)["result"]["structuredContent"], value);
    assert_eq!(
        back(3)["error"]["message"],
        format!("internal error: {name}")
    );
    assert_eq!(back(3)["error"]["data"], value);
    assert_eq!(back(4)["params"], value);
    // Written as it is but for the escapes: the raw value's line is the
    // value's.
    assert_eq!(lines[0], lines[1]);
}
