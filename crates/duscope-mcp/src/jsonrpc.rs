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

use std::fmt;

use duscope_core::envelope::json;
use serde::Serialize;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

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

/// A request's id: a string or an integer. MCP narrows JSON-RPC here: an id
/// is never null, and a fraction is not an integer.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub enum Id {
    /// An integer, kept as sent (`u64::MAX` included).
    Number(Number),
    /// A string.
    String(String),
}

impl Id {
    /// The id `value` is, when it is a string or an integer.
    pub(crate) fn from_value(value: &Value) -> Option<Id> {
        match value {
            Value::String(id) => Some(Id::String(id.clone())),
            Value::Number(id) if id.is_i64() || id.is_u64() => Some(Id::Number(id.clone())),
            _ => None,
        }
    }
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
/// an integer, `jsonrpc` is `"2.0"`, `method` is a string and `params`, when
/// present and not null, is an object (else `-32600`, with the id once it
/// was read; `-32602` for a request's positional parameters, which no MCP
/// method takes, while a notification with them is never answered). A
/// request has an `id`; a notification has none. Other members are ignored.
///
/// The line is read as literal JSON: every member of every object, at any
/// depth, is the key and the value the text holds, and no key has a meaning
/// of its own. Of a name an object holds twice, the last counts, as in most
/// JSON readers.
pub fn parse(line: &[u8]) -> Result<Incoming, Rejection> {
    let Literal(value) = serde_json::from_slice(line).map_err(|e| {
        Rejection::without_id(RpcError::new(PARSE_ERROR, format!("parse error: {e}")))
    })?;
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

/// A JSON value read as written, in which no key has a meaning of its own.
///
/// It reads as a [`Value`] reads, with the same numbers and strings, the
/// last of duplicate keys and `serde_json`'s limit of 128 levels, but for one
/// thing: `Value`'s own reader, with the `serde_json` features the workspace
/// builds with, takes an object holding one key that crate reserves for
/// itself as the JSON text in that key's string, parsed again. A message
/// read that way can differ from the one the client sent and showed, and
/// from the one a reader without that rule sees, so the server reads every
/// message, and each value in it, through this reader alone.
struct Literal(Value);

impl<'de> Deserialize<'de> for Literal {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Literal, D::Error> {
        deserializer.deserialize_any(LiteralVisitor).map(Literal)
    }
}

/// Reads a [`Literal`].
struct LiteralVisitor;

impl<'de> Visitor<'de> for LiteralVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Ok(Number::from_f64(value).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(Literal(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut members = Map::new();
        // Of a name the object holds twice, the last counts, as `Value` reads
        // it and as most JSON readers do: JSON leaves that to the reader.
        while let Some((key, Literal(value))) = map.next_entry::<String, Literal>()? {
            members.insert(key, value);
        }
        Ok(Value::Object(members))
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
