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

/// P5-MCP-04: `_meta`'s two 2026-07-28 members, each held in the key alone,
/// are read as written: a version held in it is no string, and capabilities
/// held in it are the object that holds the key, which the server takes as
/// capabilities, whatever the string in it spells. Read again through
/// `Value`, each would become what its string spells (the version a string,
/// the capabilities a number), and the request's version would change.
#[test]
fn p5_mcp_04_meta_s_version_and_capabilities_held_in_the_key_are_read_as_keys() {
    const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
    const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
    let held = |text: &str| json!({KEY: text});
    let version_error =
        RpcError::invalid_params(format!("_meta[\"{VERSION_KEY}\"] must be a string"));
    let cases = [
        (
            json!({VERSION_KEY: held(r#""2026-07-28""#), CAPABILITIES_KEY: {}}),
            Err(version_error),
        ),
        (
            json!({VERSION_KEY: "2026-07-28", CAPABILITIES_KEY: held("1")}),
            Ok("2026-07-28"),
        ),
    ];
    for (meta, expected) in cases {
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list",
            "params": {"_meta": meta}})
        .to_string();
        let read = params(&line);
        assert_eq!(read["_meta"], meta, "{line}");
        assert_eq!(
            crate::discover::request_version(Some(&read)),
            Some(expected),
            "{line}"
        );
    }
}

/// The line of a request whose id is the JSON text `id`.
fn with_id(id: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#)
}

/// P5-MCP-04: an id is a JSON number's value, however written: a whole
/// number a 64-bit integer holds is an id, answered as an integer, and a
/// fraction or a whole number past both integers is refused as before.
#[test]
fn p5_mcp_04_an_integral_number_is_an_id_answered_as_an_integer() {
    let ids: &[(&str, Value)] = &[
        ("1e2", json!(100)),
        ("-0", json!(0)),
        ("0.0", json!(0)),
        ("100.0", json!(100)),
        ("-5e0", json!(-5)),
        ("2.5e1", json!(25)),
        ("4294967296.0", json!(4_294_967_296_u64)),
        // 2^50 either way, the last whole numbers taken as floats.
        ("1125899906842624.0", json!(1_125_899_906_842_624_u64)),
        ("-1.125899906842624e15", json!(-1_125_899_906_842_624_i64)),
        // Written as integers, as sent, as before, past 2^50 too.
        ("9007199254740993", json!(9_007_199_254_740_993_u64)),
        ("-9007199254740993", json!(-9_007_199_254_740_993_i64)),
        ("18446744073709551615", json!(u64::MAX)),
        ("-9223372036854775808", json!(i64::MIN)),
        ("7", json!(7)),
    ];
    for (text, expected) in ids {
        let line = with_id(text);
        let Ok(Incoming::Request(request)) = parse(line.as_bytes()) else {
            panic!("refused: {line}");
        };
        let answer = result_line(&request.id, &json!({})).unwrap();
        let back: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(&back["id"], expected, "{line}");
        // Written as an integer: no fraction, no exponent.
        let written = back["id"].to_string();
        assert!(
            written.bytes().all(|b| b == b'-' || b.is_ascii_digit()),
            "{line}: {written}"
        );
        // A cancellation naming it either way names the same call.
        assert_eq!(
            Id::from_value(&serde_json::from_str(text).unwrap()),
            Id::from_value(expected),
            "{line}"
        );
    }
    let no_id = Err(Rejection {
        id: None,
        error: RpcError::invalid_request("id must be a string or an integer"),
    });
    for text in [
        "1.5",
        "-0.5",
        "1e-1",
        "1e30",
        "-1e30",
        // Past 2^50 a float is refused, whole or not: it may be another
        // number, rounded to it as it was read. 2^50 + 1 either way; 2^53 - 1,
        // which reads as 2^53 - 2 without serde_json's `float_roundtrip`;
        // 2^53 and 2^53 + 1, which reads as 2^53 with it and as 2^53 + 2
        // without; 2^63 and 2^64 - 2^11 written as floats; the integers just
        // past the 64-bit ones, which read as floats, the one below
        // `i64::MIN` as `i64::MIN`.
        "1125899906842625.0",
        "-1.125899906842625e15",
        "9007199254740991.0",
        "9007199254740992.0",
        "9007199254740993.0",
        "-9007199254740993.0",
        "-9.223372036854775808e18",
        "1.8446744073709549568e19",
        "18446744073709551616",
        "-9223372036854775809",
        "1.8446744073709552e19",
        "-9.223372036854777856e18",
        "null",
        "true",
        "[1]",
        "{}",
    ] {
        let line = with_id(text);
        assert_eq!(parse(line.as_bytes()), no_id, "{line}");
    }
}

/// A whole number written as a float is read as itself or refused, never as
/// another, however it is written, up to 2^54 either way; and within 2^50,
/// written plainly (`N.0`, `Ne0`), it is read as itself. How `serde_json`
/// rounds depends on its `float_roundtrip` feature, which the workspace's
/// tests turn on and the binary does not: the test holds in both builds.
#[test]
fn p5_mcp_04_a_whole_float_id_is_read_as_itself_or_refused() {
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    for round in 0..4_000_u32 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let bits = [20, 46, 49, 50, 51, 52, 53, 54][usize::try_from(round % 8).unwrap()];
        let whole = (state >> 11) % (1 << bits);
        let digits = whole.to_string();
        let scientific = if digits.len() > 1 {
            format!("{}.{}e{}", &digits[..1], &digits[1..], digits.len() - 1)
        } else {
            format!("{digits}e0")
        };
        // Written plainly, and every other way.
        let forms = [
            (format!("{whole}.0"), true),
            (format!("{whole}e0"), true),
            (format!("{whole}.00"), false),
            (format!("{whole}0e-1"), false),
            (format!("{whole}000e-3"), false),
            (format!("{whole}.000000000000000000000"), false),
            (scientific, false),
        ];
        let negative = Number::from(-i64::try_from(whole).unwrap());
        for (sign, value) in [("", Number::from(whole)), ("-", negative)] {
            let value = Id::Number(value);
            for (form, plain) in &forms {
                let text = format!("{sign}{form}");
                let read = Id::from_value(&serde_json::from_str(&text).unwrap());
                assert!(
                    read.is_none() || read.as_ref() == Some(&value),
                    "{text}: {read:?}"
                );
                if *plain && whole <= 1 << 50 {
                    assert_eq!(read.as_ref(), Some(&value), "{text}");
                }
            }
        }
    }
}

/// The request `{"jsonrpc":"2.0",<id>"method":"tools/call","params":
/// {"name":"x","arguments":{"a":[0,…]}}}` with `zeros` zeros, `id` the
/// text before `"method"` (an id member and its comma, or nothing): eight
/// values and the zeros, with an id.
fn zeros(id: &str, zeros: usize) -> String {
    let array = vec!["0"; zeros].join(",");
    format!(
        r#"{{"jsonrpc":"2.0",{id}"method":"tools/call","params":{{"name":"x","arguments":{{"a":[{array}]}}}}}}"#
    )
}

/// The data of a refusal past either limit of a message: both limits.
fn limits() -> Value {
    json!({"max_message_values": 131_072, "max_message_objects": 65_536})
}

/// P5-MCP-04: a message holds at most 131,072 JSON values. Past that it is
/// refused `-32600`, with its id wherever the id is, and the limits in the
/// data; the checks made before a request's other members are read decide
/// as they do for any line.
#[test]
fn p5_mcp_04_a_message_past_the_values_is_refused_with_its_id() {
    assert_eq!(MAX_MESSAGE_VALUES, 131_072);
    let most = MAX_MESSAGE_VALUES - 8;
    let line = zeros(r#""id":7,"#, most);
    assert!(line.len() < crate::transport::MAX_MESSAGE_BYTES);
    let read = params(&line);
    assert_eq!(read["arguments"]["a"].as_array().map(Vec::len), Some(most));
    let past = Err(Rejection {
        id: Some(Id::Number(7u64.into())),
        error: RpcError::invalid_request("the message holds more than 131072 JSON values")
            .with_data(limits()),
    });
    assert_eq!(parse(zeros(r#""id":7,"#, most + 1).as_bytes()), past);
    // The id after the values, an id written as a float, the last of two.
    let late = format!(
        r#"{{"jsonrpc":"2.0","method":"m","params":{{"a":[{}]}},"id":"late"}}"#,
        vec!["[]"; MAX_MESSAGE_VALUES].join(",")
    );
    let rejection = parse(late.as_bytes()).unwrap_err();
    assert_eq!(rejection.id, Some(Id::String("late".to_owned())));
    assert_eq!(rejection.error.data, Some(limits()));
    let float = parse(zeros(r#""id":7e0,"#, most + 1).as_bytes());
    assert_eq!(float, past);
    let twice = parse(zeros(r#""id":[1],"id":7,"#, most + 1).as_bytes());
    assert_eq!(twice, past);
    // No id: refused without one (the line holds one value fewer); an id
    // neither a string nor an integer: refused for that, as any line is.
    let anonymous = parse(zeros("", most + 2).as_bytes()).unwrap_err();
    assert_eq!(anonymous.id, None);
    assert_eq!(anonymous.error.data, Some(limits()));
    let bad_id = parse(zeros(r#""id":1.5,"#, most + 1).as_bytes()).unwrap_err();
    assert_eq!(
        bad_id,
        Rejection {
            id: None,
            error: RpcError::invalid_request("id must be a string or an integer"),
        }
    );
    // An id that is itself past the values is no id.
    let huge_id = format!(
        r#"{{"jsonrpc":"2.0","id":[{}],"method":"m"}}"#,
        vec!["0"; MAX_MESSAGE_VALUES].join(",")
    );
    assert_eq!(parse(huge_id.as_bytes()).unwrap_err().error, bad_id.error);
    // A response is a response, whatever it holds.
    let response = format!(
        r#"{{"jsonrpc":"2.0","id":3,"result":[{}]}}"#,
        vec!["0"; MAX_MESSAGE_VALUES].join(",")
    );
    assert_eq!(
        parse(response.as_bytes()),
        Ok(Incoming::Response(Some(Id::Number(3u64.into()))))
    );
    // A batch is refused as one.
    let batch = format!("[{}]", vec!["0"; MAX_MESSAGE_VALUES].join(","));
    let refused = parse(batch.as_bytes()).unwrap_err();
    assert_eq!(refused.id, None);
    assert_eq!(
        refused.error,
        RpcError::invalid_request("batches are not supported; send one message per line")
    );
    // A line that is not JSON further on is a parse error, as it is
    // without the values.
    let broken = format!("{} x", zeros(r#""id":7,"#, most + 1));
    let refused = parse(broken.as_bytes()).unwrap_err();
    let error = serde_json::from_str::<Value>(&broken).unwrap_err();
    assert_eq!(refused.id, None);
    assert_eq!(refused.error.code, PARSE_ERROR);
    assert_eq!(refused.error.message, format!("parse error: {error}"));
}

/// `depth` objects of one member, each but the innermost holding the next,
/// around a zero: `{"":{"":0}}` for 2, and `0` for none.
fn chain(depth: usize) -> String {
    format!("{}0{}", r#"{"":"#.repeat(depth), "}".repeat(depth))
}

/// The request `{"jsonrpc":"2.0","id":7,"method":"tools/call","params":
/// {"name":"x","arguments":{"a":[…]}}}` whose array holds chains of 100
/// objects of one member ([`chain`]), and one of fewer, `objects` in all:
/// three objects and eight values more.
fn chains(objects: usize) -> String {
    let mut chains = vec![chain(100); objects / 100];
    chains.push(chain(objects % 100));
    format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"x","arguments":{{"a":[{}]}}}}}}"#,
        chains.join(",")
    )
}

/// P5-MCP-04: a message holds at most 65,536 JSON objects, each counted
/// among its values too: objects of one member nested in one another, the
/// shape that holds the most objects for its values, are refused past it,
/// as a message past the values is, though their values are well within
/// that limit.
#[test]
fn p5_mcp_04_a_message_past_the_objects_is_refused_with_its_id() {
    fn objects(value: &Value) -> usize {
        match value {
            Value::Array(items) => items.iter().map(objects).sum(),
            Value::Object(members) => 1 + members.values().map(objects).sum::<usize>(),
            _ => 0,
        }
    }
    assert_eq!(MAX_MESSAGE_OBJECTS, 65_536);
    let most = MAX_MESSAGE_OBJECTS - 3;
    let line = chains(most);
    assert!(line.len() < crate::transport::MAX_MESSAGE_BYTES);
    let read = params(&line);
    assert_eq!(objects(&read["arguments"]["a"]), most);
    let past = Err(Rejection {
        id: Some(Id::Number(7u64.into())),
        error: RpcError::invalid_request("the message holds more than 65536 JSON objects")
            .with_data(limits()),
    });
    assert_eq!(parse(chains(most + 1).as_bytes()), past);
    // Empty objects count as any other: a value each, and an object.
    let empty = |count: usize| {
        format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"m","params":{{"a":[{}]}}}}"#,
            vec!["{}"; count].join(",")
        )
    };
    assert!(matches!(
        parse(empty(MAX_MESSAGE_OBJECTS - 2).as_bytes()),
        Ok(Incoming::Request(_))
    ));
    assert_eq!(parse(empty(MAX_MESSAGE_OBJECTS - 1).as_bytes()), past);
}

/// P5-MCP-04: the largest arguments each tool's schema allows, as
/// `tools/call` requests, hold a small part of the values, and of the
/// objects, a message may:
/// every array a tool takes has a `maxItems` of at most 1,024 (`exclude`,
/// `glob`, `items`), but for `fields`, whose names are a row's, counted
/// here at 64, more than any verb's rows have. (`--roots` is the server's
/// command line, not a message.)
#[test]
fn p5_mcp_04_the_largest_real_requests_hold_few_values() {
    /// The values `value` holds, and the objects.
    fn count(value: &Value) -> (usize, usize) {
        let inner = match value {
            Value::Array(items) => items.iter().map(count).collect::<Vec<_>>(),
            Value::Object(members) => members.values().map(count).collect(),
            _ => Vec::new(),
        };
        inner.iter().fold(
            (1, usize::from(value.is_object())),
            |(values, objects), (more, more_objects)| (values + more, objects + more_objects),
        )
    }
    /// The largest value `schema` allows, as far as counting goes: every
    /// array at its `maxItems` (64 without one), every object with each of
    /// its properties.
    fn largest(schema: &Value) -> Value {
        match schema["type"].as_str() {
            Some("array") => {
                let most = schema["maxItems"].as_u64().unwrap_or(64);
                Value::Array(vec![
                    largest(&schema["items"]);
                    usize::try_from(most).unwrap()
                ])
            }
            Some("object") => Value::Object(
                schema["properties"]
                    .as_object()
                    .map(|properties| {
                        properties
                            .iter()
                            .map(|(name, property)| (name.clone(), largest(property)))
                            .collect()
                    })
                    .unwrap_or_default(),
            ),
            _ => json!(0),
        }
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tools/schemas");
    let mut tools = 0;
    let mut most = (0, String::new());
    let mut most_objects = (0, String::new());
    for file in std::fs::read_dir(&dir).unwrap() {
        let schema: Value =
            serde_json::from_slice(&std::fs::read(file.unwrap().path()).unwrap()).unwrap();
        let name = schema["title"].as_str().unwrap().to_owned();
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            },
            "name": name, "arguments": largest(&schema)}});
        let (values, objects) = count(&line);
        assert!(values * 16 < MAX_MESSAGE_VALUES, "{name}: {values}");
        assert!(objects * 16 < MAX_MESSAGE_OBJECTS, "{name}: {objects}");
        most_objects = most_objects.max((objects, name.clone()));
        most = most.max((values, name));
        tools += 1;
    }
    assert!(tools >= 12, "{tools} schemas in {}", dir.display());
    eprintln!(
        "the largest real request holds {} values: {}; the most objects, {}: {}",
        most.0, most.1, most_objects.0, most_objects.1
    );
}
