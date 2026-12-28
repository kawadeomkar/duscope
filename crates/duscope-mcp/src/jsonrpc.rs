//! JSON-RPC 2.0 messages as MCP carries them on stdio, in both protocol
//! revisions duscope serves (2026-07-28 and 2025-11-25): one request,
//! notification or response per line, never a batch.
//!
//! [`parse`] turns one line into an [`Incoming`] message, or into the
//! [`Rejection`] the transport answers it with. It reads the line as plain
//! JSON, every key of every object a key and nothing more, so the server
//! acts on the message the client sent, showed and had approved. Of a name
//! an object holds twice, the last counts, as in most JSON readers: JSON
//! leaves that to the reader.
//! Outgoing messages are written as compact JSON, as duscope writes it
//! ([`duscope_core::envelope::json`]): its strings escape every control
//! character, DEL and C1 among them, so no message ever holds a newline, or
//! a character a terminal showing it would act on.

use std::cell::Cell;
use std::fmt;

use duscope_core::envelope::json;
use serde::Serialize;
use serde::de::{
    self, Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Map, Number, Value, json};

/// The JSON-RPC version every message names.
pub const VERSION: &str = "2.0";

/// Not JSON, or not UTF-8.
pub const PARSE_ERROR: i64 = -32700;
/// JSON, but not one request or notification.
pub const INVALID_REQUEST: i64 = -32600;
/// A request for a method the server does not have.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// A method's parameters it cannot accept.
pub const INVALID_PARAMS: i64 = -32602;
/// A failure inside the server.
pub const INTERNAL_ERROR: i64 = -32603;
/// duscope's own: the server is busy, and the request was not taken. MCP
/// reserves `-32000` to `-32099` for itself and earlier implementations, and
/// asks that a new code lie outside `-32768` to `-32000`.
pub const SERVER_BUSY: i64 = -31000;

/// The most JSON values one message may hold: 131,072. Every number,
/// string, boolean, null, array and object counts one, at any depth. A
/// parsed value takes a 32-byte slot, so this bounds what reading one line
/// can make, where its 1 MiB had bounded it alone: a line of 500,000 zeros
/// had made one array of 16 MiB of slots, which macOS's allocator kept once
/// it was freed, so that a client sending one such line after another left
/// the server holding about 1 GB. An array now takes 4 MiB of slots at most.
/// Every request duscope's tools take holds a few thousand values at most;
/// one holding more than the queue's bytes
/// ([`crate::worker::MAX_QUEUED_BYTES`]) still fits.
pub const MAX_MESSAGE_VALUES: usize = 131_072;

/// The most JSON objects one message may hold: 65,536, each counted among
/// its values too ([`MAX_MESSAGE_VALUES`]). An object takes a node of its
/// own, about 630 bytes for up to eleven members, twenty times a value's
/// slot: within the values alone, objects of one member nested in one
/// another, every value but the innermost an object, held about 80 MiB by
/// the queue's measure ([`crate::worker::MAX_QUEUED_BYTES`]). With at most
/// half the values objects, no shape holds more than 44 MiB by that
/// measure: objects of one member each holding a short string
/// (`[{"":"a"},…]`) hold about 43.5 MiB, and 43.94 MiB with one of the
/// strings taking the rest of the line's 1 MiB. Every request duscope's
/// tools take holds about a hundred objects at most.
pub const MAX_MESSAGE_OBJECTS: usize = 65_536;

/// A request's id: a string or an integer. MCP narrows JSON-RPC here: an id
/// is never null, and a fraction is not an integer.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub enum Id {
    /// An integer, kept as sent (`u64::MAX` included) when written as one,
    /// and written back as one when JSON wrote it otherwise (`1e2` as 100).
    Number(Number),
    /// A string.
    String(String),
}

impl Id {
    /// The id `value` is, when it is a string or an integer.
    pub(crate) fn from_value(value: &Value) -> Option<Id> {
        match value {
            Value::String(id) => Some(Id::String(id.clone())),
            Value::Number(id) => integer(id).map(Id::Number),
            _ => None,
        }
    }
}

/// `number` as an integer: as sent when it is written as one, in the range
/// of an `i64` or a `u64`; and a number read as a float (one written with a
/// fraction or an exponent, `-0`, or an integer past those ranges) when that
/// float is a whole number of at most 2^50 either way (`1e2` is 100, `-0` and
/// `0.0` are 0), since JSON numbers are values, however written. `None` for
/// a fraction, and for a float past 2^50, which may be another whole number
/// rounded to it as it was read, so that two ids the client told apart would
/// be answered as one: `-9223372036854775809` reads as `i64::MIN`.
///
/// Why 2^50, not 2^53, the last whole number a float holds every one below:
/// how `serde_json` rounds a long literal depends on its features. Without
/// `float_roundtrip`, as the binary builds it, it rounds the digits to a
/// float, then divides or multiplies by a power of ten, rounding again, so
/// that `9007199254740991.0`, below 2^53, reads as `9007199254740990`; with
/// it, as the workspace's tests build it (a dev-dependency enables it), it
/// rounds once, so that `9007199254740993.0` reads as 2^53. Either way a
/// float read is within a few roundings of the number written, less than 1
/// within 2^50, so a whole float there is the whole number written, when one
/// was. Written `N.0` or `Ne0`, a whole number reads as itself; written with
/// more digits than it needs, it can read as a fraction without
/// `float_roundtrip`, and is refused (`1125899906842622.00`). A literal
/// holding more digits than a float keeps, a fraction too, can still read
/// as the whole number nearest it (`100.0000000000000001` as 100).
// The comparisons are exact by design, and each cast is of a whole number
// checked to be in range first.
#[allow(
    clippy::float_cmp,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn integer(number: &Number) -> Option<Number> {
    /// 2^50: within it, a whole number a float reads as is the one written.
    const EXACT: f64 = 1_125_899_906_842_624.0;
    if number.is_i64() || number.is_u64() {
        return Some(number.clone());
    }
    let float = number.as_f64()?;
    if float.trunc() != float || float.abs() > EXACT {
        return None;
    }
    // `-0` is `0.0` here too.
    Some(if float >= 0.0 {
        Number::from(float as u64)
    } else {
        Number::from(float as i64)
    })
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Id::Number(id) => write!(f, "{id}"),
            Id::String(id) => write!(f, "{id:?}"),
        }
    }
}

/// A request: the client waits for its one response.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// The id the response carries back.
    pub id: Id,
    /// The method's name.
    pub method: String,
    /// The named parameters; `None` when the request had none.
    pub params: Option<Map<String, Value>>,
}

/// A notification: never answered, not even with an error.
#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    /// The method's name.
    pub method: String,
    /// The named parameters; `None` when the notification had none.
    pub params: Option<Map<String, Value>>,
}

/// One message read from the client.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    /// A request, to answer.
    Request(Request),
    /// A notification, never answered.
    Notification(Notification),
    /// A response, with its id if it had a readable one. MCP clients send
    /// none (duscope sends no requests): the transport logs it and goes on,
    /// since answering it could start an exchange of errors without end.
    Response(Option<Id>),
    /// A notification, by its method, whose params are positional, which no
    /// MCP method takes. A notification is never answered, not even with
    /// this error: the transport logs it and goes on.
    PositionalNotification(String),
}

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RpcError {
    /// One of the codes above, or a code the method defines.
    pub code: i64,
    /// One sentence on what was wrong.
    pub message: String,
    /// What else the client may need, such as a limit or a list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// An error with `code` and `message` and no data.
    pub fn new(code: i64, message: impl Into<String>) -> RpcError {
        RpcError {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// The same error carrying `data`.
    #[must_use]
    pub fn with_data(mut self, data: Value) -> RpcError {
        self.data = Some(data);
        self
    }

    /// `-32601` for `method`.
    pub fn method_not_found(method: &str) -> RpcError {
        RpcError::new(METHOD_NOT_FOUND, format!("method not found: {method}"))
    }

    /// `-32602`: `message` says which parameter and why.
    pub fn invalid_params(message: impl fmt::Display) -> RpcError {
        RpcError::new(INVALID_PARAMS, format!("invalid params: {message}"))
    }

    /// `-32603`: `message` says what failed.
    pub fn internal(message: impl fmt::Display) -> RpcError {
        RpcError::new(INTERNAL_ERROR, format!("internal error: {message}"))
    }

    fn invalid_request(message: impl fmt::Display) -> RpcError {
        RpcError::new(INVALID_REQUEST, format!("invalid request: {message}"))
    }
}

/// One line for a log: the message, whose text may come from the client,
/// with its control characters escaped, then the code.
impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message.escape_debug(), self.code)
    }
}

/// A line the server cannot take as a message: the error it answers with,
/// and the request's id when one could be read.
#[derive(Clone, Debug, PartialEq)]
pub struct Rejection {
    /// The id the error response carries; `None` leaves it out, as MCP's
    /// schema has an error response do when the id could not be read.
    pub id: Option<Id>,
    /// The error.
    pub error: RpcError,
}

impl Rejection {
    fn without_id(error: RpcError) -> Rejection {
        Rejection { id: None, error }
    }
}

/// One line of input, without its newline, as a message.
///
/// The checks, in order: the line is JSON (else `-32700`); it is one object,
/// not a batch (else `-32600`); a response is recognised by its `result` or
/// `error` and no `method`, and never answered; a present `id` is a string or
/// an integer (a number whose value is a whole number a 64-bit integer
/// holds, however written: `1e2` is the id 100, answered as `100`),
/// `jsonrpc` is `"2.0"`, `method` is a string and `params`, when
/// present and not null, is an object (else `-32600`, with the id once it
/// was read; `-32602` for a request's positional parameters, which no MCP
/// method takes, while a notification with them is never answered). A
/// request has an `id`; a notification has none. Other members are ignored.
///
/// The line is read as literal JSON: every member of every object, at any
/// depth, is the key and the value the text holds, and no key has a meaning
/// of its own. Of a name an object holds twice, the last counts, as in most
/// JSON readers.
///
/// A line holding more than [`MAX_MESSAGE_VALUES`] values, or more than
/// [`MAX_MESSAGE_OBJECTS`] objects, is not read past the one that tips it
/// over: it is refused `-32600`, with its id when it names one.
pub fn parse(line: &[u8]) -> Result<Incoming, Rejection> {
    let values = Values::default();
    let value = match (read_literal(line, &values), values.over.get()) {
        (Ok(value), _) => value,
        (Err(_), Some(past)) => return past_the_values(line, past),
        (Err(e), None) => {
            return Err(Rejection::without_id(RpcError::new(
                PARSE_ERROR,
                format!("parse error: {e}"),
            )));
        }
    };
    let mut object = match value {
        Value::Object(object) => object,
        Value::Array(_) => {
            return Err(Rejection::without_id(RpcError::invalid_request(
                "batches are not supported; send one message per line",
            )));
        }
        _ => {
            return Err(Rejection::without_id(RpcError::invalid_request(
                "a message is a JSON object",
            )));
        }
    };
    if !object.contains_key("method")
        && (object.contains_key("result") || object.contains_key("error"))
    {
        return Ok(Incoming::Response(
            object.get("id").and_then(Id::from_value),
        ));
    }
    let id = match object.get("id") {
        None => None,
        Some(value) => Some(Id::from_value(value).ok_or_else(|| {
            Rejection::without_id(RpcError::invalid_request(
                "id must be a string or an integer",
            ))
        })?),
    };
    let refuse = |error: RpcError| Rejection {
        id: id.clone(),
        error,
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some(VERSION) {
        return Err(refuse(RpcError::invalid_request(
            r#"jsonrpc must be "2.0""#,
        )));
    }
    let method = match object.remove("method") {
        Some(Value::String(method)) => method,
        Some(_) => return Err(refuse(RpcError::invalid_request("method must be a string"))),
        None => return Err(refuse(RpcError::invalid_request("method is missing"))),
    };
    let params = match object.remove("params") {
        None | Some(Value::Null) => None,
        Some(Value::Object(params)) => Some(params),
        Some(Value::Array(_)) if id.is_none() => {
            return Ok(Incoming::PositionalNotification(method));
        }
        Some(Value::Array(_)) => {
            return Err(refuse(RpcError::invalid_params(
                "params must be an object of named parameters",
            )));
        }
        Some(_) => {
            return Err(refuse(RpcError::invalid_request(
                "params must be an object",
            )));
        }
    };
    Ok(match id {
        Some(id) => Incoming::Request(Request { id, method, params }),
        None => Incoming::Notification(Notification { method, params }),
    })
}

/// `line` as one JSON value, read as [`Literal`] reads it, the whole line:
/// as `serde_json::from_slice` reads, with `values` counting what it makes.
fn read_literal(line: &[u8], values: &Values) -> serde_json::Result<Value> {
    let mut reader = serde_json::Deserializer::from_slice(line);
    let value = Literal(values).deserialize(&mut reader)?;
    reader.end()?;
    Ok(value)
}

/// How many more values, and objects, one message may make
/// ([`MAX_MESSAGE_VALUES`], [`MAX_MESSAGE_OBJECTS`]), and which limit it
/// tried to pass, if it did.
struct Values {
    left: Cell<usize>,
    objects_left: Cell<usize>,
    over: Cell<Option<Past>>,
}

/// The limit a message tried to pass.
#[derive(Clone, Copy)]
enum Past {
    /// [`MAX_MESSAGE_VALUES`].
    Values,
    /// [`MAX_MESSAGE_OBJECTS`].
    Objects,
}

impl Default for Values {
    fn default() -> Values {
        Values {
            left: Cell::new(MAX_MESSAGE_VALUES),
            objects_left: Cell::new(MAX_MESSAGE_OBJECTS),
            over: Cell::new(None),
        }
    }
}

impl Values {
    /// Counts one more value, or refuses it past the limit, which stops the
    /// read where it is.
    fn take<E: de::Error>(&self) -> Result<(), E> {
        let Some(left) = self.left.get().checked_sub(1) else {
            self.over.set(Some(Past::Values));
            return Err(E::custom(format_args!(
                "more than {MAX_MESSAGE_VALUES} values"
            )));
        };
        self.left.set(left);
        Ok(())
    }

    /// Counts one more object, a value too, or refuses it past either limit.
    fn take_object<E: de::Error>(&self) -> Result<(), E> {
        self.take()?;
        let Some(left) = self.objects_left.get().checked_sub(1) else {
            self.over.set(Some(Past::Objects));
            return Err(E::custom(format_args!(
                "more than {MAX_MESSAGE_OBJECTS} objects"
            )));
        };
        self.objects_left.set(left);
        Ok(())
    }
}

/// The rejection, or the response, a line past [`MAX_MESSAGE_VALUES`] or
/// [`MAX_MESSAGE_OBJECTS`] (`past` says which) is: the line is read again
/// for its outline alone ([`Outline`]), which holds none of its values but
/// the id, so that the checks [`parse`] makes before it reads a request's
/// other members decide as they would have: a line that is not JSON further
/// on is a parse error, a batch is refused as one, a response is a
/// response, and a request is refused with its id.
fn past_the_values(line: &[u8], past: Past) -> Result<Incoming, Rejection> {
    let outline = serde_json::from_slice::<Outline>(line).map_err(|e| {
        Rejection::without_id(RpcError::new(PARSE_ERROR, format!("parse error: {e}")))
    })?;
    let Outline::Object {
        id,
        method,
        response,
    } = outline
    else {
        return Err(Rejection::without_id(RpcError::invalid_request(
            "batches are not supported; send one message per line",
        )));
    };
    if !method && response {
        return Ok(Incoming::Response(id.and_then(|id| id.0)));
    }
    let id = match id {
        None => None,
        Some(OutlineId(Some(id))) => Some(id),
        Some(OutlineId(None)) => {
            return Err(Rejection::without_id(RpcError::invalid_request(
                "id must be a string or an integer",
            )));
        }
    };
    let message = match past {
        Past::Values => format!("the message holds more than {MAX_MESSAGE_VALUES} JSON values"),
        Past::Objects => {
            format!("the message holds more than {MAX_MESSAGE_OBJECTS} JSON objects")
        }
    };
    Err(Rejection {
        id,
        error: RpcError::invalid_request(message).with_data(json!({
            "max_message_values": MAX_MESSAGE_VALUES,
            "max_message_objects": MAX_MESSAGE_OBJECTS,
        })),
    })
}

/// A JSON value read as written, in which no key has a meaning of its own,
/// counted against the values and the objects one message may make.
///
/// It reads as a [`Value`] reads, with the same numbers and strings, the
/// last of duplicate keys and `serde_json`'s limit of 128 levels, but for two
/// things. `Value`'s own reader, with the `serde_json` features the workspace
/// builds with, takes an object holding one key that crate reserves for
/// itself as the JSON text in that key's string, parsed again. A message
/// read that way can differ from the one the client sent and showed, and
/// from the one a reader without that rule sees, so the server reads every
/// message, and each value in it, through this reader alone. And it stops
/// at the value past [`MAX_MESSAGE_VALUES`], or the object past
/// [`MAX_MESSAGE_OBJECTS`].
#[derive(Clone, Copy)]
struct Literal<'a>(&'a Values);

impl<'de> DeserializeSeed<'de> for Literal<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Literal<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::Null)
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        self.0.take()?;
        Ok(Number::from_f64(value).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::String(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        self.0.take()?;
        let mut values = Vec::new();
        while let Some(value) = seq.next_element_seed(self)? {
            values.push(value);
        }
        // A slot a value and no more: grown by pushes, an array of one value
        // keeps four, 128 bytes, which objects of one member each holding
        // such an array would add to what the objects' limit bounds.
        values.shrink_to_fit();
        Ok(Value::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        self.0.take_object()?;
        let mut members = Map::new();
        // Of a name the object holds twice, the last counts, as `Value` reads
        // it and as most JSON readers do: JSON leaves that to the reader.
        while let Some(key) = map.next_key::<String>()? {
            let value = map.next_value_seed(self)?;
            members.insert(key, value);
        }
        Ok(Value::Object(members))
    }
}

/// What a line says of itself at its top, read without holding its values
/// (each read as [`IgnoredAny`], which keeps nothing), but the id's: for a
/// line past [`MAX_MESSAGE_VALUES`] or [`MAX_MESSAGE_OBJECTS`], to answer it
/// as [`parse`] would.
enum Outline {
    /// One object.
    Object {
        /// Its `id`, the last one, when it has one.
        id: Option<OutlineId>,
        /// Whether it has a `method`.
        method: bool,
        /// Whether it has a `result` or an `error`.
        response: bool,
    },
    /// Anything else: past the values, only an array can be.
    Other,
}

impl<'de> Deserialize<'de> for Outline {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Outline, D::Error> {
        deserializer.deserialize_any(OutlineVisitor)
    }
}

/// Reads an [`Outline`].
struct OutlineVisitor;

impl<'de> Visitor<'de> for OutlineVisitor {
    type Value = Outline;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Outline, E> {
        Ok(Outline::Other)
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Outline, E> {
        Ok(Outline::Other)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Outline, E> {
        Ok(Outline::Other)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Outline, E> {
        Ok(Outline::Other)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Outline, E> {
        Ok(Outline::Other)
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Outline, E> {
        Ok(Outline::Other)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Outline, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Outline::Other)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Outline, A::Error> {
        let (mut id, mut method, mut response) = (None, false, false);
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "id" => id = Some(map.next_value::<OutlineId>()?),
                name => {
                    method |= name == "method";
                    response |= name == "result" || name == "error";
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Outline::Object {
            id,
            method,
            response,
        })
    }
}

/// An id as [`Outline`] reads it: a string or an integer, as
/// [`Id::from_value`] takes them, or `None` for any other value, which is
/// read as [`IgnoredAny`].
struct OutlineId(Option<Id>);

impl<'de> Deserialize<'de> for OutlineId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<OutlineId, D::Error> {
        deserializer.deserialize_any(OutlineIdVisitor)
    }
}

/// Reads an [`OutlineId`].
struct OutlineIdVisitor;

impl<'de> Visitor<'de> for OutlineIdVisitor {
    type Value = OutlineId;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<OutlineId, E> {
        Ok(OutlineId(None))
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<OutlineId, E> {
        Ok(OutlineId(None))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<OutlineId, E> {
        Ok(OutlineId(Id::from_value(&Value::Number(value.into()))))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<OutlineId, E> {
        Ok(OutlineId(Id::from_value(&Value::Number(value.into()))))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<OutlineId, E> {
        Ok(OutlineId(
            Number::from_f64(value).and_then(|number| Id::from_value(&Value::Number(number))),
        ))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<OutlineId, E> {
        Ok(OutlineId(Some(Id::String(value.to_owned()))))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<OutlineId, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(OutlineId(None))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OutlineId, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(OutlineId(None))
    }
}

#[derive(Serialize)]
struct ResultResponse<'a, R: ?Sized> {
    jsonrpc: &'static str,
    id: &'a Id,
    result: &'a R,
}

#[derive(Serialize)]
struct ErrorResponse<'a> {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a Id>,
    error: &'a RpcError,
}

#[derive(Serialize)]
struct OutgoingNotification<'a> {
    jsonrpc: &'static str,
    method: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<&'a Value>,
}

fn line(message: &impl Serialize) -> serde_json::Result<Vec<u8>> {
    let mut line = json::to_vec(message)?;
    line.push(b'\n');
    Ok(line)
}

/// The line of the response to `id` with `result`, newline included:
/// a [`Value`], or JSON already written ([`serde_json::value::RawValue`]),
/// which goes out as it is but for DEL and C1, escaped there too (the same
/// value).
pub fn result_line<R: Serialize + ?Sized>(id: &Id, result: &R) -> serde_json::Result<Vec<u8>> {
    line(&ResultResponse {
        jsonrpc: VERSION,
        id,
        result,
    })
}

/// The line of an error response, newline included; `id` is `None` when the
/// request's id could not be read.
pub fn error_line(id: Option<&Id>, error: &RpcError) -> serde_json::Result<Vec<u8>> {
    line(&ErrorResponse {
        jsonrpc: VERSION,
        id,
        error,
    })
}

/// The line of a notification to the client, newline included.
pub fn notification_line(method: &str, params: Option<&Value>) -> serde_json::Result<Vec<u8>> {
    line(&OutgoingNotification {
        jsonrpc: VERSION,
        method,
        params,
    })
}

#[cfg(test)]
mod tests;
