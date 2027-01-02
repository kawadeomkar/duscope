//! The tool registry: what `tools/list` lists and `tools/call` runs.
//!
//! A tool is a verb seen from MCP. It names itself, describes itself, carries
//! its hand-written input schema, and turns a call's arguments into its
//! verb's command line, every path and saved scan going through [`Roots`]
//! first. The binary runs that command line in its own process, as
//! `duscope <verb> --json` would run ([`Runner`]), and the result carries
//! what the verb wrote, byte for byte, as `structuredContent`, beside a
//! one-line text block. A verb that fails, and a call refused before its
//! verb runs, answer with `isError: true`, the error envelope, and the
//! error's message and hint as the text, which tells the model what to do
//! next. The text block is for display: the characters that would drive a
//! terminal or reorder, hide or break text are shown in it as escapes
//! ([`printable`]), as the command line shows them to people; the envelope
//! carries names as they are, which a client reads as data.
//!
//! `tools/list` is the same in every answer: the tools sorted by name, each
//! with its input schema, its annotations (`openWorldHint` always false) and
//! `_meta["anthropic/maxResultSizeChars"]` equal to `--max-chars` (none
//! under `--max-chars 0`, which never spills; past [`MAX_RESULT_CHARS`],
//! the most Claude Code takes, the server spills and declares at that). No
//! tool declares an output schema: its result is its verb's envelope, or the
//! error envelope, or the spill stub. A result stays within it,
//! counted in UTF-16 code units as a client counts: the verb puts an
//! envelope past `--max-chars` less [`RESERVED_CHARS`] in a file and
//! returns the stub, which fits that too; the text block takes at most
//! [`TEXT_CHARS`]; an error envelope is never spilled: past it, a failed
//! delete's plan leaves out its last items, then the error's message and
//! hint are cut. A tool
//! that deletes is listed only under `--allow-delete`, and refused as an
//! unknown tool without it.
//!
//! A call runs on the server's worker ([`crate::worker`]), which gives it a
//! deadline ([`Tool::deadline`]), runs its verb once what earlier calls left
//! running has ended ([`Runner::settled`]), and passes the runner the flag
//! that a cancellation or the deadline sets and the count that progress
//! reports ([`Runner::run_call`]).
//!
//! The input schemas are a subset of JSON Schema that `validate` checks in
//! full, as JSON Schema 2020-12 reads it: an object of named properties,
//! each a string, integer, number, boolean or array of those or of objects
//! of those, with `enum`, bounds, a string's length, an array's item count
//! and `pattern`. Registering a schema that uses any other keyword fails, so
//! no part of a schema goes unchecked; so does a length on what is not a
//! string, which JSON Schema would not check. An integer is any number with
//! no fraction, `5.0` and `1e2` among them, and its verb is given it in
//! digits (`Schema::integers`). Every integer a shipped tool takes has a
//! `minimum` and a `maximum` its verb takes, each within 2^53 of zero, where
//! a JSON number holds every integer exactly, so the checks compare exactly
//! and the verb takes every value they let through.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use duscope_core::envelope::fit::{self, Count};
use duscope_core::index::ScanId;
use duscope_core::query::Regex;
use duscope_core::query::cursor::Cursor;
use duscope_core::query::sql;
use duscope_walk::Attrs;
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use crate::jsonrpc::RpcError;
use crate::roots::{Refusal, Roots, Visibility};
use crate::worker::{self, CallSignals};

mod by_type;
mod caches;
mod delete;
mod diff;
mod explain;
mod query;
mod scan;
mod scans;
mod schema;
mod stale;
mod summary;
mod top;

/// The tools duscope offers.
pub fn shipped() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(scan::Scan),
        Box::new(scans::Scans),
        Box::new(summary::Summary),
        Box::new(top::Top),
        Box::new(by_type::ByType),
        Box::new(stale::Stale),
        Box::new(caches::Caches),
        Box::new(explain::Explain),
        Box::new(query::Query),
        Box::new(schema::Schema),
        Box::new(diff::Diff),
        Box::new(delete::Delete),
    ]
}

/// The longest tool name: Gemini CLI cuts names at 63 characters, and
/// Claude Code drops `mcp__<server>__<tool>` past 128.
pub const MAX_NAME_CHARS: usize = 63;

/// What a tool may do, as its annotations tell a client. `openWorldHint` is
/// always false: duscope reads the local file system, nothing beyond it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Annotations {
    /// It changes nothing.
    pub read_only: bool,
    /// It may delete or overwrite something.
    pub destructive: bool,
    /// Calling it twice with the same arguments does what calling it once
    /// does.
    pub idempotent: bool,
}

/// A verb's command line: the verb and its arguments, without `duscope`,
/// `--json` or the server's own flags, which the runner adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    /// The verb.
    pub verb: &'static str,
    /// Its flags and paths.
    pub args: Vec<OsString>,
}

/// What a verb run for a tool wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The JSON envelope, as `--json` writes it, without its newline: the
    /// verb's result, the spill stub, or the error envelope.
    pub json: String,
    /// Whether the verb succeeded (exit 0).
    pub ok: bool,
}

/// What a tool reads besides its arguments.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// The roots every path and saved scan goes through.
    pub roots: &'a Roots,
    /// Where the saved scans are.
    pub index_dir: &'a Path,
}

/// A tool: a verb as an MCP client calls it.
pub trait Tool: Send + Sync {
    /// The tool's name, `duscope_<verb>`.
    fn name(&self) -> &'static str;

    /// What the tool answers, for the model choosing a tool.
    fn description(&self) -> &'static str;

    /// The input schema, as JSON text.
    fn input_schema(&self) -> &'static str;

    /// The verb its calls run, known before its arguments are checked: what
    /// a call past its deadline tells the client to run in a terminal. `None`,
    /// the default, names the binary alone.
    fn verb(&self) -> Option<&'static str> {
        None
    }

    /// What the tool may do.
    fn annotations(&self) -> Annotations;

    /// Whether a client must ask its user before every call, whatever its
    /// approval mode (`_meta["anthropic/requiresUserInteraction"]`).
    fn requires_user_interaction(&self) -> bool {
        false
    }

    /// How long a call may run before it is answered `deadline_exceeded`
    /// and its verb is told to stop: 30 seconds unless the tool says
    /// otherwise.
    fn deadline(&self) -> Duration {
        worker::DEADLINE
    }

    /// The command line for `arguments`, which the input schema accepted.
    fn invocation(
        &self,
        arguments: &Map<String, Value>,
        context: &Context<'_>,
    ) -> Result<Invocation, Refusal>;

    /// The one-line text block of a result the verb returned successfully.
    fn summary(&self, envelope: &Value) -> String;

    /// The text block of a result the verb returned successfully, for a call
    /// of `arguments`, which passed their checks: the
    /// [`summary`](Tool::summary), or, for an envelope the verb put in a file
    /// past `--max-chars`, where the file is. A tool whose text names what
    /// the call sent reads `arguments`.
    fn text(&self, envelope: &Value, arguments: &Map<String, Value>) -> String {
        let _ = arguments;
        match envelope.get("spilled") {
            Some(spill) => spilled_text(spill),
            None => self.summary(envelope),
        }
    }

    /// The text block of a call refused before its verb ran, or whose verb
    /// failed, for a call of `arguments`: the error's message and hint, as
    /// one line of two sentences. A tool whose errors name what the call
    /// sent, at any length, shortens those names, so that the reason and the
    /// hint fit the text block.
    fn failure_text(&self, envelope: &Value, arguments: &Map<String, Value>) -> String {
        let _ = arguments;
        error_text(envelope)
    }
}

/// Runs a tool's verb: the binary, in its own process.
pub trait Runner: Send + Sync {
    /// Runs `invocation` as `duscope <verb> <args> --json` would, with the
    /// server's index directory and `--max-chars`, and returns what it wrote.
    fn run(&self, invocation: &Invocation) -> Outcome;

    /// Runs `invocation` as [`run`](Runner::run) does, for a call the server
    /// may cancel or time out: a scan stops once `call.cancel` is set, and
    /// counts each entry it reads into `call.entries`, which the server
    /// reports as progress. The default runs it as `run` does, reading
    /// neither.
    fn run_call(&self, invocation: &Invocation, call: &CallSignals) -> Outcome {
        let _ = call;
        self.run(invocation)
    }

    /// The error envelope of a call refused before its verb ran, as the verb
    /// would have written it.
    fn refuse(&self, refusal: &Refusal) -> Outcome;

    /// Waits, until `until`, for what earlier calls left running that no
    /// verb may run beside: whether it has all ended. The default waits for
    /// the `duscope_query` statements answered at their deadlines and still
    /// running ([`sql::settled`]): one holds the memory it took, and
    /// `SQLite`'s memory limit is the process's.
    fn settled(&self, until: Instant) -> bool {
        sql::settled(until)
    }
}

/// A tool that cannot be registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryError {
    /// The tool.
    pub tool: String,
    /// What is wrong with it.
    pub message: String,
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tool {}: {}", self.tool, self.message)
    }
}

impl std::error::Error for RegistryError {}

/// A registered tool, its input schema read once.
struct Entry {
    tool: Box<dyn Tool>,
    input: Box<RawValue>,
    schema: Schema,
}

/// The characters of `--max-chars` a tool's result keeps for its text block
/// and its own fields (`content`, `isError`, `_meta` and the like): the
/// verb's envelope, or the stub in its place, takes at most the rest.
pub const RESERVED_CHARS: usize = 1_000;

/// The most characters a result's text block takes, as JSON writes it: a
/// longer one is cut, and ends with an ellipsis.
pub const TEXT_CHARS: usize = 600;

/// The most `_meta["anthropic/maxResultSizeChars"]` a tool may declare:
/// Claude Code takes no larger figure. A server given a larger
/// `--max-chars` keeps its results within this, and declares it.
pub const MAX_RESULT_CHARS: usize = 500_000;

/// The tools a server offers.
pub struct Registry {
    tools: BTreeMap<&'static str, Entry>,
    max_chars: usize,
    allow_delete: bool,
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .field("max_chars", &self.max_chars)
            .field("allow_delete", &self.allow_delete)
            .finish()
    }
}

impl Registry {
    /// An empty registry whose tools declare `max_chars`, at most
    /// [`MAX_RESULT_CHARS`], and whose results stay within that; listing the
    /// tools that delete only when `allow_delete`.
    pub fn new(max_chars: usize, allow_delete: bool) -> Registry {
        Registry {
            tools: BTreeMap::new(),
            max_chars: max_chars.min(MAX_RESULT_CHARS),
            allow_delete,
        }
    }

    /// Adds `tool`, once its name and input schema pass. A destructive tool is
    /// left out without `--allow-delete`, and is not an error.
    pub fn register(&mut self, tool: Box<dyn Tool>) -> Result<(), RegistryError> {
        let name = tool.name();
        let failed = |message: String| RegistryError {
            tool: name.to_owned(),
            message,
        };
        let valid_name = !name.is_empty()
            && name.len() <= MAX_NAME_CHARS
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid_name {
            return Err(failed(format!(
                "a name is 1 to {MAX_NAME_CHARS} letters, digits, `_` or `-`"
            )));
        }
        if self.tools.contains_key(name) {
            return Err(failed("registered twice".to_owned()));
        }
        if tool.annotations().destructive && !self.allow_delete {
            return Ok(());
        }
        // The schema goes out as written, its keys in the author's order, on
        // one line.
        let text = tool.input_schema();
        let parsed: Value = serde_json::from_str(text)
            .map_err(|e| failed(format!("the input schema is not JSON: {e}")))?;
        if !parsed.is_object() {
            return Err(failed("the input schema is not an object".to_owned()));
        }
        let input = RawValue::from_string(minify(text))
            .map_err(|e| failed(format!("the input schema: {e}")))?;
        let schema =
            Schema::read(&parsed).map_err(|message| failed(format!("input schema: {message}")))?;
        self.tools.insert(
            name,
            Entry {
                tool,
                input,
                schema,
            },
        );
        Ok(())
    }

    /// The registered tools' names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.tools.keys().copied()
    }

    /// `tools/list`'s `tools`, sorted by name.
    pub fn list(&self) -> Vec<ListedTool<'_>> {
        self.tools
            .values()
            .map(|entry| {
                let annotations = entry.tool.annotations();
                let mut meta = Map::new();
                // `--max-chars 0` never spills: no size is declared.
                if self.max_chars > 0 {
                    meta.insert(
                        "anthropic/maxResultSizeChars".to_owned(),
                        json!(self.max_chars),
                    );
                }
                if entry.tool.requires_user_interaction() {
                    meta.insert("anthropic/requiresUserInteraction".to_owned(), json!(true));
                }
                ListedTool {
                    name: entry.tool.name(),
                    description: entry.tool.description(),
                    input_schema: &entry.input,
                    annotations: ListedAnnotations {
                        read_only_hint: annotations.read_only,
                        destructive_hint: annotations.destructive,
                        idempotent_hint: annotations.idempotent,
                        open_world_hint: false,
                    },
                    meta,
                }
            })
            .collect()
    }

    /// Answers `tools/call`'s `params`: an unknown tool or malformed params
    /// are a protocol error; arguments the schema refuses, a path or scan the
    /// roots refuse, and a verb that fails are a result with `isError`.
    pub fn call(
        &self,
        params: Option<&Map<String, Value>>,
        context: &Context<'_>,
        runner: &dyn Runner,
    ) -> Result<CallResult, RpcError> {
        let prepared = self.prepare(params, context)?;
        prepared.result(prepared.run(runner, &CallSignals::default()))
    }

    /// `tools/call`'s `params`, ready to run: the tool they name and its
    /// arguments, which [`Prepared::run`] checks, under the call's deadline.
    /// An unknown tool or malformed params are a protocol error.
    pub fn prepare<'a>(
        &'a self,
        params: Option<&'a Map<String, Value>>,
        context: &Context<'a>,
    ) -> Result<Prepared<'a>, RpcError> {
        let params = params.ok_or_else(|| RpcError::invalid_params("tools/call needs params"))?;
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("tools/call's name must be a string"))?;
        let entry = self.tools.get(name).ok_or_else(|| {
            RpcError::invalid_params(format!(
                "unknown tool {}: tools/list lists the tools",
                name.escape_debug()
            ))
        })?;
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => None,
            Some(Value::Object(arguments)) => Some(arguments),
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "tools/call's arguments must be an object",
                ));
            }
        };
        Ok(Prepared {
            tool: entry.tool.as_ref(),
            schema: &entry.schema,
            arguments,
            context: *context,
            max_chars: self.max_chars,
            invocation: OnceLock::new(),
        })
    }
}

/// A `tools/call` whose tool is known, ready to run: its arguments are
/// checked on the call's own thread, under its deadline, since binding a
/// path to the roots reads the file system and reading a saved scan's id
/// opens the index files.
pub struct Prepared<'a> {
    tool: &'a dyn Tool,
    schema: &'a Schema,
    arguments: Option<&'a Map<String, Value>>,
    context: Context<'a>,
    /// `--max-chars`, which the result stays within.
    max_chars: usize,
    /// The command line the arguments make, or the refusal they get, once
    /// they have been checked.
    invocation: OnceLock<Result<Invocation, Refusal>>,
}

impl fmt::Debug for Prepared<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prepared")
            .field("tool", &self.tool.name())
            .field("invocation", &self.invocation.get())
            .finish()
    }
}

impl Prepared<'_> {
    /// The tool called.
    pub fn tool(&self) -> &dyn Tool {
        self.tool
    }

    /// The verb the call runs; `None` for a call refused before its verb
    /// runs. While the arguments are still being checked, the verb the tool
    /// says it runs.
    pub fn verb(&self) -> Option<&'static str> {
        match self.invocation.get() {
            Some(checked) => checked.as_ref().ok().map(|invocation| invocation.verb),
            None => self.tool.verb(),
        }
    }

    /// What the call's verb writes, run by `runner` for the call `call`
    /// signals, bound to the roots its arguments were checked against
    /// ([`CallSignals::bound`]), once they pass; or, for a call refused
    /// before its verb runs, the error envelope the verb would have
    /// written. A call stopped while its arguments were checked still
    /// reaches its verb, which finds it stopped.
    pub fn run(&self, runner: &dyn Runner, call: &CallSignals) -> Outcome {
        match self.invocation.get_or_init(|| self.check()) {
            Ok(invocation) => runner.run_call(invocation, &call.bound(self.context.roots)),
            Err(refusal) => runner.refuse(refusal),
        }
    }

    /// The command line the arguments make, or why they are refused: once
    /// they pass the schema, the tool reads each integer in digits.
    fn check(&self) -> Result<Invocation, Refusal> {
        let none = Map::new();
        let arguments = self.arguments.unwrap_or(&none);
        self.schema.check(self.tool.name(), arguments)?;
        let arguments = self.schema.integers(arguments);
        self.tool.invocation(&arguments, &self.context)
    }

    /// The call's result, from what its verb wrote.
    pub fn result(&self, outcome: Outcome) -> Result<CallResult, RpcError> {
        let none = Map::new();
        let arguments = self.arguments.unwrap_or(&none);
        CallResult::new(self.tool, arguments, outcome, self.max_chars)
    }
}

/// One tool as `tools/list` lists it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedTool<'a> {
    name: &'static str,
    description: &'static str,
    input_schema: &'a RawValue,
    annotations: ListedAnnotations,
    #[serde(rename = "_meta")]
    meta: Map<String, Value>,
}

/// The protocol's four hints, each a boolean.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)]
struct ListedAnnotations {
    read_only_hint: bool,
    destructive_hint: bool,
    idempotent_hint: bool,
    open_world_hint: bool,
}

/// A text content block.
#[derive(Debug, Serialize)]
struct Text {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
}

/// `tools/call`'s result: the text block, the envelope, and whether it is
/// an error.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallResult {
    content: [Text; 1],
    structured_content: Box<RawValue>,
    is_error: bool,
}

impl CallResult {
    /// The result of `tool`'s verb, which wrote `outcome` for a call of
    /// `arguments`, within `--max-chars` `max_chars` (0: no limit).
    fn new(
        tool: &dyn Tool,
        arguments: &Map<String, Value>,
        outcome: Outcome,
        max_chars: usize,
    ) -> Result<CallResult, RpcError> {
        let mut parsed: Value = serde_json::from_str(&outcome.json).map_err(|e| {
            RpcError::internal(format!("{} wrote no JSON envelope: {e}", tool.name()))
        })?;
        let text = if outcome.ok {
            tool.text(&parsed, arguments)
        } else {
            tool.failure_text(&parsed, arguments)
        };
        // An error is never spilled: past the envelope's share of the limit,
        // a failed delete's plan leaves out its last items, which the text
        // says; then the message and the hint, which may quote what the call
        // sent, are cut, the longer first.
        let share = max_chars.saturating_sub(RESERVED_CHARS);
        let over = |parsed: &Value| Count::Utf16.json(parsed).saturating_sub(share);
        let cut = !outcome.ok && max_chars > 0 && over(&parsed) > 0;
        let mut left_out = None;
        if cut {
            let excess = over(&parsed);
            left_out = leave_out_items(&mut parsed, excess);
            let excess = over(&parsed);
            if excess > 0 {
                cut_error(&mut parsed, excess);
            }
        }
        let text = one_line(&text);
        let text = match left_out {
            Some((left, of)) => {
                let note = format!(
                    " The result leaves out the plan's last {left} of its {of} items, to fit \
                     the server's --max-chars."
                );
                // The note is a sentence of its own: the text before it,
                // whose hint has no full stop, gets one.
                let text = shortened(text, TEXT_CHARS - 1 - fit::written(&note, Count::Utf16));
                let stop = if text.ends_with(['.', '!', '?', '…']) {
                    ""
                } else {
                    "."
                };
                text + stop + &note
            }
            None => shortened(text, TEXT_CHARS),
        };
        // Compact JSON holds no newline, which would end the message early;
        // anything else is written again.
        let raw = if cut || outcome.json.contains('\n') {
            serde_json::value::to_raw_value(&parsed)
        } else {
            RawValue::from_string(outcome.json)
        }
        .map_err(|e| RpcError::internal(format!("{}: {e}", tool.name())))?;
        Ok(CallResult {
            content: [Text { kind: "text", text }],
            structured_content: raw,
            is_error: !outcome.ok,
        })
    }

    /// Whether the result is an error.
    pub fn is_error(&self) -> bool {
        self.is_error
    }

    /// The envelope, as the verb wrote it.
    pub fn structured_content(&self) -> &str {
        self.structured_content.get()
    }
}

/// An error envelope's message and hint, as one line of two sentences.
fn error_text(envelope: &Value) -> String {
    error_text_naming(envelope, &str::to_owned)
}

/// An error envelope's message, as `named` writes it, and its hint, as one
/// line of two sentences.
fn error_text_naming(envelope: &Value, named: &dyn Fn(&str) -> String) -> String {
    let error = &envelope["error"];
    let message = named(error["message"].as_str().unwrap_or("the verb failed"));
    let stop = if message.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    match error["hint"].as_str() {
        Some(hint) => format!("{message}{stop} {hint}"),
        None => format!("{message}{stop}"),
    }
}

/// The text of a result the verb put in a file, past `--max-chars`: where
/// the file is, and what to do instead; for an object (`rows` 0), which
/// has no preview, only where it is.
fn spilled_text(spill: &Value) -> String {
    let path = spill["path"].as_str().unwrap_or("a file");
    if spill["rows"] == 0 {
        return format!(
            "The result passed the server's --max-chars: the envelope is in {path} ({} bytes). \
             Read the file",
            spill["bytes"]
        );
    }
    format!(
        "The result passed the server's --max-chars: its {} rows are in {path} ({} bytes), and \
         the preview holds the first that fit. Ask for fewer rows or fields, or read the file",
        spill["rows"], spill["bytes"]
    )
}

/// `text` on one line, for people: the characters [`printable`] escapes
/// are shown as escapes, a line break as `\x0a` and a carriage return as
/// `\x0d`, as the command line shows them.
fn one_line(text: &str) -> String {
    printable(text).into_owned()
}

/// `text` as people are shown it, as the command line shows it in its
/// tables and on stderr: each control character (C0, DEL, C1), bidirectional
/// formatting character, zero-width space or joiner, and line or paragraph
/// separator as its escape, `\x` and its code point in hex (`\x1b`, `\x9b`,
/// `\x202e`), so that a file name in a text block a client prints can
/// neither drive its terminal nor reorder, hide or break the text around it;
/// and a backslash as `\\`, so that no name passes for an escape.
#[must_use]
pub fn printable(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|c| c == '\\' || escaped(c)) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if c == '\\' {
            out.push_str("\\\\");
        } else if escaped(c) {
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Whether people are shown `c` as its escape ([`printable`]): a control
/// character (C0, DEL, C1); a bidirectional formatting character (U+061C,
/// U+200E-U+200F, U+202A-U+202E, U+2066-U+2069); a zero-width space or
/// joiner (U+200B-U+200D, U+2060, U+FEFF); or a line or paragraph separator
/// (U+2028, U+2029). The same characters as the command line's.
fn escaped(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// The lists that name a failed delete's items, in the order given: its
/// plan's and its query's paths.
const ITEM_LISTS: [&str; 2] = ["/result/plan/items", "/query/paths"];

/// Leaves out the last items of a failed delete's plan, and their paths in
/// its query, until `envelope` is `excess` characters shorter or none is
/// left, so that those it keeps are whole and the first given: how many it
/// left out, of how many; `None` for an envelope with no plan, or when it
/// left out none.
fn leave_out_items(envelope: &mut Value, excess: usize) -> Option<(usize, usize)> {
    let total = envelope.pointer(ITEM_LISTS[0])?.as_array()?.len();
    let mut kept = total;
    let mut saved = 0;
    while saved < excess && kept > 0 {
        kept -= 1;
        for pointer in ITEM_LISTS {
            let Some(list) = envelope.pointer_mut(pointer).and_then(Value::as_array_mut) else {
                continue;
            };
            while list.len() > kept {
                if let Some(last) = list.pop() {
                    // The item, and the comma before it.
                    saved += Count::Utf16.json(&last) + usize::from(!list.is_empty());
                }
            }
        }
    }
    (kept < total).then_some((total - kept, total))
}

/// Cuts the message and the hint of `envelope`'s error, the longer first,
/// until the envelope is `excess` characters shorter, or they are empty.
fn cut_error(envelope: &mut Value, excess: usize) {
    let Some(error) = envelope.get_mut("error").and_then(Value::as_object_mut) else {
        return;
    };
    let keys = ["message", "hint"];
    let mut words = Value::Array(
        keys.iter()
            .map(|key| error.get(*key).cloned().unwrap_or(Value::Null))
            .collect(),
    );
    fit::cut(&mut words, excess, Count::Utf16);
    if let Value::Array(words) = words {
        for (key, word) in keys.into_iter().zip(words) {
            if word.is_string() {
                error.insert(key.to_owned(), word);
            }
        }
    }
}

/// `text`, cut to take at most `most` characters as JSON writes it, counted
/// as a client counts them, an ellipsis ending one that was cut.
fn shortened(text: String, most: usize) -> String {
    let length = fit::written(&text, Count::Utf16);
    if length <= most {
        return text;
    }
    let mut value = Value::String(text);
    // The ellipsis takes one.
    fit::cut(&mut value, length - most + 1, Count::Utf16);
    let mut text = match value {
        Value::String(text) => text,
        _ => String::new(),
    };
    text.push('…');
    text
}

/// JSON text without the whitespace between its tokens, strings untouched.
fn minify(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for c in text.chars() {
        if in_string {
            out.push(c);
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
        } else if c == '"' {
            in_string = true;
            out.push(c);
        } else if !c.is_whitespace() {
            out.push(c);
        }
    }
    out
}

/// The input schema, read into the checks `validate` makes.
#[derive(Debug, Clone)]
struct Schema {
    properties: BTreeMap<String, Property>,
    required: Vec<String>,
}

/// One property's checks.
#[derive(Debug, Clone)]
struct Property {
    kind: Kind,
    items: Option<Box<Property>>,
    /// An object's properties (`Kind::Object`, as an array's items alone).
    object: Option<Box<Schema>>,
    choices: Option<Vec<Value>>,
    minimum: Option<f64>,
    maximum: Option<f64>,
    min_length: Option<u64>,
    max_length: Option<u64>,
    min_items: Option<u64>,
    max_items: Option<u64>,
    pattern: Option<Regex>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    String,
    Integer,
    Number,
    Boolean,
    Array,
    Object,
}

/// Keywords that describe and check nothing.
const ANNOTATION_KEYWORDS: [&str; 6] = [
    "$schema",
    "$id",
    "title",
    "description",
    "default",
    "examples",
];

impl Schema {
    /// The checks `schema` asks for, or what in it `validate` cannot
    /// check.
    fn read(schema: &Value) -> Result<Schema, String> {
        let object = schema.as_object().ok_or("not an object")?;
        for key in object.keys() {
            let known = ["type", "properties", "required", "additionalProperties"];
            if !known.contains(&key.as_str()) && !ANNOTATION_KEYWORDS.contains(&key.as_str()) {
                return Err(format!("the keyword {key} is not one the server checks"));
            }
        }
        if object.get("type") != Some(&json!("object")) {
            return Err("its type must be object".to_owned());
        }
        if object.get("additionalProperties") != Some(&json!(false)) {
            return Err("it must set additionalProperties to false".to_owned());
        }
        let mut properties = BTreeMap::new();
        if let Some(listed) = object.get("properties") {
            let listed = listed.as_object().ok_or("properties is not an object")?;
            for (name, property) in listed {
                let read = Property::read(property).map_err(|e| format!("{name}: {e}"))?;
                if read.kind == Kind::Object {
                    return Err(format!(
                        "{name}: an object is allowed only as an array's items"
                    ));
                }
                properties.insert(name.clone(), read);
            }
        }
        let required = match object.get("required") {
            None => Vec::new(),
            Some(names) => names
                .as_array()
                .ok_or("required is not an array")?
                .iter()
                .map(|name| {
                    let name = name.as_str().ok_or("required lists a non-string")?;
                    if properties.contains_key(name) {
                        Ok(name.to_owned())
                    } else {
                        Err(format!("required names {name}, which is not a property"))
                    }
                })
                .collect::<Result<_, String>>()?,
        };
        Ok(Schema {
            properties,
            required,
        })
    }

    /// An object of this schema's properties, for a message.
    fn described(&self) -> String {
        let fields: Vec<String> = self
            .properties
            .iter()
            .map(|(name, property)| {
                let required = if self.required.contains(name) {
                    ", required"
                } else {
                    ""
                };
                format!("{name} ({}{required})", property.described())
            })
            .collect();
        format!("an object with {}", fields.join(" and "))
    }

    /// Checks `arguments`: a refusal naming the first argument wrong.
    fn check(&self, tool: &str, arguments: &Map<String, Value>) -> Result<(), Refusal> {
        validate(self, arguments).map_err(|message| Refusal {
            code: "usage",
            message,
            hint: format!("Call {tool} with the arguments its input schema in tools/list names"),
        })
    }
}

impl Property {
    fn read(schema: &Value) -> Result<Property, String> {
        let object = schema.as_object().ok_or("not an object")?;
        // An array's items may be an object of plain properties, which a
        // call's value is checked against as the arguments themselves are.
        if object.get("type").and_then(Value::as_str) == Some("object") {
            return Property::object(schema);
        }
        let known = [
            "type",
            "items",
            "enum",
            "minimum",
            "maximum",
            "minLength",
            "maxLength",
            "minItems",
            "maxItems",
            "pattern",
        ];
        for key in object.keys() {
            if !known.contains(&key.as_str()) && !ANNOTATION_KEYWORDS.contains(&key.as_str()) {
                return Err(format!("the keyword {key} is not one the server checks"));
            }
        }
        let kind = match object.get("type").and_then(Value::as_str) {
            Some("string") => Kind::String,
            Some("integer") => Kind::Integer,
            Some("number") => Kind::Number,
            Some("boolean") => Kind::Boolean,
            Some("array") => Kind::Array,
            _ => {
                return Err(
                    "type must be string, integer, number, boolean, array or object".to_owned(),
                );
            }
        };
        let items = match (kind, object.get("items")) {
            (Kind::Array, Some(items)) => {
                let items = Property::read(items).map_err(|e| format!("items: {e}"))?;
                if items.kind == Kind::Array {
                    return Err("items may not be arrays".to_owned());
                }
                Some(Box::new(items))
            }
            (Kind::Array, None) => return Err("an array needs items".to_owned()),
            (_, Some(_)) => return Err("items is for arrays".to_owned()),
            (_, None) => None,
        };
        let number = |key: &str| -> Result<Option<f64>, String> {
            object
                .get(key)
                .map(|v| v.as_f64().ok_or(format!("{key} is not a number")))
                .transpose()
        };
        let count = |key: &str| -> Result<Option<u64>, String> {
            object
                .get(key)
                .map(|v| v.as_u64().ok_or(format!("{key} is not a count")))
                .transpose()
        };
        if kind != Kind::Array
            && (object.contains_key("minItems") || object.contains_key("maxItems"))
        {
            return Err("minItems and maxItems are for arrays".to_owned());
        }
        // JSON Schema counts a length on a string alone: on anything else
        // the keyword checks nothing, which the server would not say.
        if kind != Kind::String
            && (object.contains_key("minLength") || object.contains_key("maxLength"))
        {
            return Err("minLength and maxLength are for strings".to_owned());
        }
        let pattern = object
            .get("pattern")
            .map(|p| {
                let p = p.as_str().ok_or("pattern is not a string")?;
                Regex::new(p).map_err(|e| format!("pattern: {e}"))
            })
            .transpose()?;
        let choices = object
            .get("enum")
            .map(|v| v.as_array().cloned().ok_or("enum is not an array"))
            .transpose()?;
        Ok(Property {
            kind,
            items,
            object: None,
            choices,
            minimum: number("minimum")?,
            maximum: number("maximum")?,
            min_length: count("minLength")?,
            max_length: count("maxLength")?,
            min_items: count("minItems")?,
            max_items: count("maxItems")?,
            pattern,
        })
    }

    /// An array's items as an object of plain properties.
    fn object(schema: &Value) -> Result<Property, String> {
        let shape = Schema::read(schema)?;
        if let Some(name) = shape.properties.iter().find_map(|(name, property)| {
            matches!(property.kind, Kind::Array | Kind::Object).then_some(name)
        }) {
            return Err(format!("{name}: an object's properties are plain values"));
        }
        Ok(Property {
            kind: Kind::Object,
            items: None,
            object: Some(Box::new(shape)),
            choices: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            min_items: None,
            max_items: None,
            pattern: None,
        })
    }

    /// What `value` should be, for a message.
    fn wanted(&self) -> String {
        if let Some(choices) = &self.choices {
            let listed: Vec<String> = choices.iter().map(Value::to_string).collect();
            return format!("one of {}", listed.join(", "));
        }
        let kind = match self.kind {
            Kind::String => "a string",
            Kind::Integer => "an integer",
            Kind::Number => "a number",
            Kind::Boolean => "true or false",
            Kind::Array => "an array",
            Kind::Object => "an object",
        };
        match (self.minimum, self.maximum) {
            (Some(lo), Some(hi)) => format!("{kind} from {lo} to {hi}"),
            (Some(lo), None) => format!("{kind} of at least {lo}"),
            (None, Some(hi)) => format!("{kind} of at most {hi}"),
            (None, None) => kind.to_owned(),
        }
    }

    /// The bounds of the property's length: a string's characters, or an
    /// array's items.
    fn length_bounds(&self) -> (Option<u64>, Option<u64>) {
        if self.kind == Kind::Array {
            (self.min_items, self.max_items)
        } else {
            (self.min_length, self.max_length)
        }
    }

    /// Every check of the property, for a message: its kind and bounds,
    /// then its length and pattern; an array's items described in turn.
    fn described(&self) -> String {
        let what = match (&self.items, &self.object) {
            (Some(items), _) => format!("an array of ({})", items.described()),
            (None, Some(object)) => object.described(),
            (None, None) => self.wanted(),
        };
        let length = match self.length_bounds() {
            (Some(lo), Some(hi)) => format!(", {lo} to {hi} long"),
            (Some(lo), None) => format!(", at least {lo} long"),
            (None, Some(hi)) => format!(", at most {hi} long"),
            (None, None) => String::new(),
        };
        let pattern = self
            .pattern
            .as_ref()
            .map_or_else(String::new, |p| format!(", matching {}", p.as_str()));
        format!("{what}{length}{pattern}")
    }

    /// Whether `value` passes.
    fn accepts(&self, value: &Value) -> bool {
        let typed = match self.kind {
            Kind::String => value.is_string(),
            Kind::Integer => integral(value).is_some(),
            Kind::Number => value.is_number(),
            Kind::Boolean => value.is_boolean(),
            Kind::Array => value.is_array(),
            Kind::Object => value.is_object(),
        };
        if !typed {
            return false;
        }
        if let (Value::Object(fields), Some(shape)) = (value, &self.object) {
            return validate(shape, fields).is_ok();
        }
        if self
            .choices
            .as_ref()
            .is_some_and(|c| !c.iter().any(|choice| same(choice, value)))
        {
            return false;
        }
        if let Some(x) = value.as_f64()
            && (self.minimum.is_some_and(|lo| x < lo) || self.maximum.is_some_and(|hi| x > hi))
        {
            return false;
        }
        let length = match value {
            Value::String(s) => Some(s.chars().count() as u64),
            Value::Array(items) => Some(items.len() as u64),
            _ => None,
        };
        if let Some(n) = length {
            let (lo, hi) = self.length_bounds();
            if lo.is_some_and(|lo| n < lo) || hi.is_some_and(|hi| n > hi) {
                return false;
            }
        }
        if let (Some(pattern), Some(s)) = (&self.pattern, value.as_str())
            && !pattern.is_match(s.as_bytes())
        {
            return false;
        }
        match (value, &self.items) {
            (Value::Array(values), Some(items)) => values.iter().all(|v| items.accepts(v)),
            _ => true,
        }
    }
}

/// Checks `arguments` against `schema`: every required argument present,
/// none the schema does not name, each of its type and within its bounds.
fn validate(schema: &Schema, arguments: &Map<String, Value>) -> Result<(), String> {
    if let Some(unknown) = arguments
        .keys()
        .find(|k| !schema.properties.contains_key(*k))
    {
        let names: Vec<&str> = schema.properties.keys().map(String::as_str).collect();
        return Err(if names.is_empty() {
            format!("unknown argument {unknown}: the tool takes no arguments")
        } else {
            format!(
                "unknown argument {unknown}: the tool takes {}",
                names.join(", ")
            )
        });
    }
    if let Some(missing) = schema
        .required
        .iter()
        .find(|name| !arguments.contains_key(*name))
    {
        return Err(format!("the argument {missing} is required"));
    }
    for (name, value) in arguments {
        let property = &schema.properties[name];
        if !property.accepts(value) {
            return Err(format!(
                "the argument {name} must be {}",
                property.described()
            ));
        }
    }
    Ok(())
}

/// Whether `a` and `b` are the same value as JSON Schema's `enum` compares
/// them: numbers by what they are worth, `5` and `5.0` alike.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => match (integral(a), integral(b)) {
            (Some(a), Some(b)) => a == b,
            (None, None) => a.as_f64() == b.as_f64(),
            _ => false,
        },
        _ => a == b,
    }
}

/// `value` as an integer, when it is a number with no fraction, as JSON
/// Schema counts an integer: `5`, and `5.0` and `5e0` too. One too large for
/// 64 bits, which no shipped schema's bounds let through, stays as it was
/// written.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn integral(value: &Value) -> Option<Value> {
    // 2^63 and 2^64: an `f64` below either converts exactly.
    const I64_END: f64 = 9_223_372_036_854_775_808.0;
    const U64_END: f64 = 18_446_744_073_709_551_616.0;
    if value.is_i64() || value.is_u64() {
        return Some(value.clone());
    }
    let x = value.as_f64().filter(|x| x.fract() == 0.0)?;
    Some(if (-I64_END..I64_END).contains(&x) {
        Value::from(x as i64)
    } else if (0.0..U64_END).contains(&x) {
        Value::from(x as u64)
    } else {
        value.clone()
    })
}

impl Schema {
    /// `arguments`, which passed [`Schema::check`], with each integer in
    /// digits: `5.0` as `5`, as a verb's flag takes it. Borrowed when every
    /// integer is written so already.
    fn integers<'a>(&self, arguments: &'a Map<String, Value>) -> Cow<'a, Map<String, Value>> {
        let mut out: Cow<'a, Map<String, Value>> = Cow::Borrowed(arguments);
        for (name, value) in arguments {
            let Some(property) = self.properties.get(name) else {
                continue;
            };
            if let Some(written) = property.integers(value) {
                out.to_mut().insert(name.clone(), written);
            }
        }
        out
    }
}

impl Property {
    /// `value` with each integer in it in digits, when one is not.
    fn integers(&self, value: &Value) -> Option<Value> {
        match (self.kind, value) {
            (Kind::Integer, Value::Number(n)) if n.is_f64() => integral(value),
            (Kind::Array, Value::Array(values)) => {
                let items = self.items.as_deref()?;
                let written: Vec<Option<Value>> =
                    values.iter().map(|v| items.integers(v)).collect();
                written.iter().any(Option::is_some).then(|| {
                    Value::Array(
                        values
                            .iter()
                            .zip(written)
                            .map(|(v, w)| w.unwrap_or_else(|| v.clone()))
                            .collect(),
                    )
                })
            }
            (Kind::Object, Value::Object(fields)) => {
                let shape = self.object.as_deref()?;
                match shape.integers(fields) {
                    Cow::Owned(fields) => Some(Value::Object(fields)),
                    Cow::Borrowed(_) => None,
                }
            }
            _ => None,
        }
    }
}

/// The saved scan a call names, as the roots let the client see it: what
/// the tool passes as `--scan`, and where the call's paths are read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanArgument {
    /// `--scan`'s value: `latest`, or the scan's full id.
    pub selector: String,
    /// The scan's root, which a relative path is read from; `None` for
    /// `latest`, which names no one scan.
    pub root: Option<PathBuf>,
    /// The path the call reads when it names none: the scan's root when a
    /// root holds it, else the one root under it (as `--under` reads a
    /// subtree); `None` for `latest`, or when several roots lie under it.
    pub default_path: Option<PathBuf>,
}

/// The saved scan `arguments[name]` names, when it names one: `latest`, or
/// a scan the roots show (one they hide is `scan_not_found`), never an
/// index file.
pub fn scan_argument(
    arguments: &Map<String, Value>,
    name: &str,
    context: &Context<'_>,
) -> Result<Option<ScanArgument>, Refusal> {
    let Some(selector) = arguments.get(name).and_then(Value::as_str) else {
        return Ok(None);
    };
    let selector = context.roots.scan_selector(name, selector)?;
    if selector == "latest" {
        return Ok(Some(ScanArgument {
            selector: selector.to_owned(),
            root: None,
            default_path: None,
        }));
    }
    let saved = context
        .roots
        .saved_scan(context.index_dir, name, selector)?;
    let default_path = match &saved.visibility {
        Visibility::Above(under) => match under.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        },
        _ => Some(saved.root.clone()),
    };
    Ok(Some(ScanArgument {
        selector: saved.id,
        root: Some(saved.root),
        default_path,
    }))
}

/// The path a call reads, bound to the roots: `arguments[name]` as given,
/// absolute or relative to the scan's root; else the scan's default path;
/// else the roots' one root. With several roots and nothing to go by, the
/// call is refused.
pub fn path_argument(
    arguments: &Map<String, Value>,
    name: &str,
    scan: Option<&ScanArgument>,
    roots: &Roots,
) -> Result<PathBuf, Refusal> {
    bound_argument(arguments, name, scan, roots, Roots::bound_path)
}

/// [`path_argument`], for a tool that speaks of the entry the path names:
/// a symbolic link under a root that is its last part is that entry, never
/// followed ([`Roots::bound_entry`]).
pub fn entry_argument(
    arguments: &Map<String, Value>,
    name: &str,
    scan: Option<&ScanArgument>,
    roots: &Roots,
) -> Result<PathBuf, Refusal> {
    bound_argument(arguments, name, scan, roots, Roots::bound_entry)
}

/// [`path_argument`], a path the call names bound by `bind`.
fn bound_argument(
    arguments: &Map<String, Value>,
    name: &str,
    scan: Option<&ScanArgument>,
    roots: &Roots,
    bind: fn(&Roots, &Path, Option<&Path>) -> Result<PathBuf, Refusal>,
) -> Result<PathBuf, Refusal> {
    if let Some(path) = arguments.get(name).and_then(Value::as_str) {
        let base = scan.and_then(|scan| scan.root.as_deref());
        return bind(roots, Path::new(path), base);
    }
    scan.and_then(|scan| scan.default_path.clone())
        .or_else(|| roots.default_path().map(Path::to_owned))
        .ok_or_else(|| Refusal {
            code: "usage",
            message: format!("the argument {name} is required when the server has several roots"),
            hint: format!("Call the tool again with {name} set to a path under one of the roots"),
        })
}

/// What a read-only tool never changes: it reads saved scans alone.
const READ_ONLY: Annotations = Annotations {
    read_only: true,
    destructive: false,
    idempotent: true,
};

/// A verb's arguments, built from a call's: each parameter the call sets
/// becomes its flag, a value joined to it by `=`, so that one starting with
/// `-` is never read as a flag.
struct CommandLine<'a> {
    arguments: &'a Map<String, Value>,
    args: Vec<OsString>,
}

impl<'a> CommandLine<'a> {
    fn new(arguments: &'a Map<String, Value>) -> CommandLine<'a> {
        CommandLine {
            arguments,
            args: Vec::new(),
        }
    }

    /// `arg`, whatever the call's arguments.
    fn push(&mut self, arg: impl Into<OsString>) -> &mut Self {
        self.args.push(arg.into());
        self
    }

    /// `flag`, when the boolean `name` is true.
    fn switch(&mut self, name: &str, flag: &str) -> &mut Self {
        if self.arguments.get(name).and_then(Value::as_bool) == Some(true) {
            self.push(flag);
        }
        self
    }

    /// `flag=VALUE`, for the string or integer `name`.
    fn value(&mut self, name: &str, flag: &str) -> &mut Self {
        let value = match self.arguments.get(name) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Number(number)) => number.to_string(),
            _ => return self,
        };
        self.push(format!("{flag}={value}"))
    }

    /// `flag=VALUE` for each string in the array `name`.
    fn each(&mut self, name: &str, flag: &str) -> &mut Self {
        for value in self.strings(name) {
            self.args.push(format!("{flag}={value}").into());
        }
        self
    }

    /// `flag=A,B,…`, for the array of strings `name` when it holds any.
    fn joined(&mut self, name: &str, flag: &str) -> &mut Self {
        let values = self.strings(name);
        if !values.is_empty() {
            self.push(format!("{flag}={}", values.join(",")));
        }
        self
    }

    /// The strings in the array `name`.
    fn strings(&self, name: &str) -> Vec<String> {
        self.arguments
            .get(name)
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The shared parameters of the list tools: `size`, `fields`, `limit`,
    /// for a verb that pages `cursor`, and `strict`, which a `partial_read`
    /// warning's hint offers as `--strict`.
    fn list(&mut self) -> &mut Self {
        self.value("size", "--size")
            .joined("fields", "--fields")
            .value("limit", "--limit")
            .value("cursor", "--cursor")
            .switch("strict", "--strict")
    }

    fn invocation(self, verb: &'static str) -> Invocation {
        Invocation {
            verb,
            args: self.args,
        }
    }
}

/// The command line of a read-only tool: `--no-scan`, so the verb never
/// scans or saves; `--scan` and the saved scan the call names, the one its
/// cursor pages, or else the one every tool reads with no `scan_id`
/// ([`chosen`]); the flags `flags` adds from the call's arguments; and last
/// the path, bound to the roots.
fn read_only(
    verb: &'static str,
    arguments: &Map<String, Value>,
    context: &Context<'_>,
    flags: impl FnOnce(&mut CommandLine<'_>),
) -> Result<Invocation, Refusal> {
    let scan = scan_argument(arguments, "scan_id", context)?;
    let paged = match scan {
        Some(_) => None,
        None => paged_scan(arguments, context)?,
    };
    let path = path_argument(arguments, "path", scan.as_ref(), context.roots)?;
    let mut line = CommandLine::new(arguments);
    line.push("--no-scan");
    // Access times are in a scan taken with --attrs full alone.
    let needs = if arguments.get("atime").and_then(Value::as_bool) == Some(true) {
        Attrs::Full
    } else {
        Attrs::Basic
    };
    let selector = match (scan, paged) {
        (_, Some(paged)) => Some(paged),
        (scan, None) => chosen(scan, &path, context, needs),
    };
    if let Some(selector) = selector {
        line.push("--scan").push(selector);
    }
    flags(&mut line);
    line.push(path);
    Ok(line.invocation(verb))
}

/// The `--scan` a tool that reads the saved scan at `path` passes for
/// `scan`, what the call's `scan_id` names: the scan's id; with none, or
/// `latest`, the id of the one every tool reads then
/// ([`query::latest_scan`]), so that each reads the same scan whatever its
/// verb's options, of those that hold what the call `needs`. Where none is
/// found, or the saved scans cannot be listed, what the call named, or
/// nothing: the verb then answers as it does with no scan to read.
pub(super) fn chosen(
    scan: Option<ScanArgument>,
    path: &Path,
    context: &Context<'_>,
    needs: Attrs,
) -> Option<String> {
    match scan {
        Some(scan) if scan.selector != "latest" => Some(scan.selector),
        named => query::latest_scan(context, path, false, needs)
            .ok()
            .flatten()
            .or(named.map(|scan| scan.selector)),
    }
}

/// The id of the saved scan the call's `cursor` pages, for a call that
/// names no `scan_id`. A verb reads the scan a cursor names, and a cursor is
/// the client's to write, so its scan is held to what `scan_id` is held to,
/// and more: one the roots show, by its whole id, as the server wrote it in
/// the cursor it issued. Any other (a prefix, a scan they hide, one that
/// does not exist, a file, `latest`) gets one refusal, which names none of
/// it. A cursor that does not decode is the verb's to refuse.
fn paged_scan(
    arguments: &Map<String, Value>,
    context: &Context<'_>,
) -> Result<Option<String>, Refusal> {
    let Some(text) = arguments.get("cursor").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Ok(cursor) = Cursor::decode(text) else {
        return Ok(None);
    };
    let forged = || Refusal {
        code: "invalid_cursor",
        message: "the cursor pages no saved scan under the roots".to_owned(),
        hint: "Call the tool again without cursor for the first page".to_owned(),
    };
    // Before any saved scan is looked for: the time that takes would tell
    // whether the id of one the roots hide starts with these digits.
    let Some(id) = ScanId::parse(&cursor.scan) else {
        return Err(forged());
    };
    let saved = context
        .roots
        .saved_scan(context.index_dir, "scan_id", id.as_str())
        .map_err(|refusal| match refusal.code {
            // The index directory's own fault, which every call that reads
            // a saved scan meets.
            "untrusted_index" => refusal,
            _ => forged(),
        })?;
    Ok(Some(saved.id))
}

/// The text of a list verb's envelope: how many rows of how many, under
/// which path, and how to get the next page when there is one.
fn rows_text(envelope: &Value) -> String {
    let path = envelope["query"]["path"].as_str().unwrap_or("the path");
    let rows = format!(
        "{} of {} rows under {path}",
        envelope["returned_count"], envelope["total_count"]
    );
    if envelope["next_cursor"].is_string() {
        format!("{rows}; call again with cursor set to next_cursor for the next page")
    } else {
        rows
    }
}

#[cfg(test)]
mod analysis_group_tests;
#[cfg(test)]
mod delete_tests;
#[cfg(test)]
mod scan_group_tests;
#[cfg(test)]
mod tests;
