//! P3-MCP-01: arbitrary bytes on the MCP transport's input. Whatever they are,
//! the transport frames, parses and answers them without a panic; every line
//! it writes is one well-formed JSON-RPC message; and where the reads split
//! the input changes nothing it writes. The first byte picks the read size;
//! the line limit is lowered so short inputs reach the oversized path.

#![no_main]

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, BufReader, Read, Write};
use std::sync::{Arc, Mutex};

use duscope_mcp::jsonrpc::{Notification, Request, RpcError};
use duscope_mcp::transport::{self, Handler, Outbox, Reader, Responder};
use libfuzzer_sys::fuzz_target;
use serde::de::{self, Deserialize, DeserializeOwned, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Number, Value};

/// The longest line read, in place of 1 MiB.
const LIMIT: usize = 512;

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Answers `echo` with its params, leaves `drop` unanswered (the responder
/// answers an internal error) and `abandon` abandoned, and anything else
/// with method not found.
struct Echo;

impl Handler for Echo {
    fn request(&mut self, request: Request, responder: Responder) {
        match request.method.as_str() {
            "echo" => responder
                .respond(Ok(Value::Object(request.params.unwrap_or_default())))
                .unwrap(),
            "drop" => drop(responder),
            "abandon" => responder.abandon(),
            method => responder
                .respond(Err(RpcError::method_not_found(method)))
                .unwrap(),
        }
    }

    fn notification(&mut self, _: Notification) {}
}

/// Hands out its input at most `step` bytes a read.
struct Trickle<'a> {
    rest: &'a [u8],
    step: usize,
}

impl Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.step.min(buf.len()).min(self.rest.len());
        buf[..n].copy_from_slice(&self.rest[..n]);
        self.rest = &self.rest[n..];
        Ok(n)
    }
}

/// What the transport writes for `input`, read `step` bytes at a time.
fn serve(input: &[u8], step: usize) -> Vec<u8> {
    let out = Buffer::default();
    let reader = BufReader::with_capacity(step, Trickle { rest: input, step });
    transport::run(
        Reader::with_limit(reader, LIMIT),
        &Outbox::new(out.clone()),
        &mut Echo,
    )
    .unwrap();
    out.0.lock().unwrap().clone()
}

/// Any JSON value, read as a `Value` is read but for one thing. Through
/// `deserialize_any` it is held to the same rules: each string decoded (a
/// lone surrogate refused), each number within an f64's range, fewer than
/// `serde_json`'s 128 levels. But it reads each object through a plain map
/// visitor, where a `Value`, with `serde_json`'s `raw_value` feature on,
/// takes an object whose first key is `$serde_json::private::RawValue` for
/// the JSON text in that key's string. Echo writes a client's keys sorted,
/// so valid output can put that key first.
struct Json;

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Json, D::Error> {
        deserializer.deserialize_any(Json)
    }
}

impl<'de> Visitor<'de> for Json {
    type Value = Json;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Json, E> {
        Ok(Json)
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Json, E> {
        Ok(Json)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Json, E> {
        Ok(Json)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Json, E> {
        Ok(Json)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Json, E> {
        Ok(Json)
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Json, E> {
        Ok(Json)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
        while seq.next_element::<Json>()?.is_some() {}
        Ok(Json)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
        while map.next_entry::<String, Json>()?.is_some() {}
        Ok(Json)
    }
}

/// An object's members, each kept as the JSON text it was written as.
type Members = BTreeMap<String, Box<RawValue>>;

/// The member `key` read as a `T`: `None` when it is missing or not a `T`.
fn member<T: DeserializeOwned>(members: &Members, key: &str) -> Option<T> {
    serde_json::from_str(members.get(key)?.get()).ok()
}

/// One line written: a JSON-RPC response or notification, nothing else.
///
/// The line is read twice, and neither reading gives a key a meaning of its
/// own: as [`Json`], which holds all of it to a `Value`'s rules, then as
/// [`Members`], each member read as the type its check needs.
fn check(line: &[u8]) {
    let text = String::from_utf8_lossy(line);
    serde_json::from_slice::<Json>(line).unwrap_or_else(|e| panic!("{e}: {text}"));
    let object: Members =
        serde_json::from_slice(line).unwrap_or_else(|_| panic!("not an object: {text}"));
    assert_eq!(
        member::<String>(&object, "jsonrpc").as_deref(),
        Some("2.0"),
        "{text}"
    );
    if object.contains_key("id") {
        let string = member::<String>(&object, "id").is_some();
        let integer = member::<Number>(&object, "id").is_some_and(|id| id.is_i64() || id.is_u64());
        assert!(string || integer, "a bad id: {text}");
    }
    let kinds = ["result", "error", "method"]
        .iter()
        .filter(|key| object.contains_key(**key))
        .count();
    assert_eq!(kinds, 1, "{text}");
    if object.contains_key("error") {
        let error: Members = member(&object, "error").unwrap_or_default();
        assert!(
            member::<i64>(&error, "code").is_some()
                && member::<String>(&error, "message").is_some(),
            "{text}"
        );
    } else if object.contains_key("result") {
        assert!(object.contains_key("id"), "a result without an id: {text}");
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&split, input)) = data.split_first() else {
        return;
    };
    let whole = serve(input, input.len().max(1));
    let step = usize::from(split % 64) + 1;
    assert_eq!(whole, serve(input, step), "reads of {step} bytes");
    assert!(whole.is_empty() || whole.ends_with(b"\n"));
    for line in whole.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
        check(line);
    }
});
