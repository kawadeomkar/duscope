//! `duscope_delete`: moves entries to the Trash (`clean --from`), each named
//! by its path and the handle `duscope_explain` gave for it, beside the bytes
//! the caller expects it to free.
//!
//! The server offers this tool only under `--allow-delete`; without the
//! flag it is not listed, and a call to it is an unknown tool. It reaches
//! the disk through `clean` and nothing else, so every check of that verb
//! holds. The tool only ever asks for the Trash: its command line carries
//! no way to say `--permanent`, and a value it passes on sits behind a `=`,
//! where it cannot be read as a flag.
//!
//! A call goes one of two ways. `dry_run` (the default) answers the plan
//! and moves nothing. `dry_run: false` is `--yes`. Either way the plan's
//! refusals stand: one item refused, or one whose `frees_bytes` is not
//! within 1% of its `expect_bytes` or is a directory no saved scan measured
//! (made since the scan, not entered by it, or holding what it did not
//! enter) or that a walk could not read whole, stops the whole call, as
//! `clean` stops a list it cannot wholly move; and an item that has changed
//! since the scan its handle was read from fails the call (`path_changed`).
//!
//! Each handle is verified here before the verb runs, and the path it names
//! must lie under the roots: a handle can have been issued by any `explain`
//! that shares the index directory's key, not only through this server.
//! Each item's `path` must then be that path, byte for byte, or the whole
//! call is refused before anything is planned: a handle is opaque, and the
//! path beside it is what the person approving the call reads. A handle
//! whose path is not UTF-8, which no argument can spell, is left to a
//! terminal.
//!
//! The dry run's text names the items' paths, as many as fit, and, like the
//! description, sends the agent to the person before a call that moves
//! anything, in the words the agent briefing gives for `clean`.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use duscope_core::CoreError;
use duscope_core::handle::{Handle, Key};
use duscope_core::query::clock;
use serde_json::{Map, Value};

use super::{
    Annotations, CommandLine, Context, Count, Invocation, TEXT_CHARS, Tool, error_text_naming, fit,
    one_line, spilled_text,
};
use crate::roots::Refusal;

/// What sends the agent to the person before anything moves: the words the
/// agent briefing gives for `clean`.
const ASK: &str = "Show the plan to the person. Only on their explicit yes, call duscope_delete \
                   again with the same items and dry_run set to false";

/// The most paths a dry run's text names.
const NAMED: usize = 10;

/// The most characters a refused item's quoted path takes in a refusal's
/// text block, as the block writes it ([`written`]), so that its reason and
/// hint fit whatever the path.
const SHOWN: usize = 160;

/// `clean --from HANDLE --expect-item-bytes N … (--dry-run | --yes)`.
pub struct Delete;

impl Tool for Delete {
    fn name(&self) -> &'static str {
        "duscope_delete"
    }

    fn description(&self) -> &'static str {
        "Move entries to the Trash, each named by its path and the handle duscope_explain gave \
         for it, beside the bytes its deletion should free (the plan's frees_bytes). By default \
         a dry run answers the plan and moves nothing. Show the plan to the person. Only on \
         their explicit yes, call again with dry_run set to false to move them. Trash only, \
         never a permanent delete; a refused item, a path that is not its handle's, or a size \
         off by more than 1% stops the call."
    }

    fn input_schema(&self) -> &'static str {
        include_str!("schemas/duscope_delete.input.json")
    }

    fn verb(&self) -> Option<&'static str> {
        Some("clean")
    }

    fn annotations(&self) -> Annotations {
        Annotations {
            read_only: false,
            destructive: true,
            idempotent: false,
        }
    }

    fn requires_user_interaction(&self) -> bool {
        true
    }

    fn invocation(
        &self,
        arguments: &Map<String, Value>,
        context: &Context<'_>,
    ) -> Result<Invocation, Refusal> {
        let mut line = CommandLine::new(arguments);
        let items = arguments
            .get("items")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        if !items.is_empty() {
            let key = Key::open(context.index_dir).map_err(|e| handle_refusal(&e))?;
            let now = clock::now();
            for (at, item) in items.iter().enumerate() {
                let token = item["handle"].as_str().unwrap_or_default();
                // The schema makes it required; a figure that is not there is
                // never taken as one, least of all as 0.
                let Some(expected) = item["expect_bytes"].as_u64() else {
                    return Err(Refusal {
                        code: "usage",
                        message: "every item needs expect_bytes, the bytes it should free"
                            .to_owned(),
                        hint: "Call duscope_delete with expect_bytes set on each item, from \
                               duscope_explain's freeable_now_bytes or a dry run's frees_bytes"
                            .to_owned(),
                    });
                };
                let payload = Handle::verify(&key, token, now).map_err(|e| handle_refusal(&e))?;
                let path = Path::new(OsStr::from_bytes(&payload.path));
                // The refusal names the handle's path, which may be long.
                let shown = path.display().to_string();
                context.roots.bound_item(path).map_err(|mut refusal| {
                    refusal.message = capped(&refusal.message, &[&shown]);
                    refusal
                })?;
                named_by_its_handle(at, item, &payload.path)?;
                line.push(format!("--from={token}"));
                line.push(format!("--expect-item-bytes={expected}"));
            }
        }
        if arguments.get("dry_run").and_then(Value::as_bool) == Some(false) {
            line.push("--yes");
        } else {
            line.push("--dry-run");
        }
        Ok(line.invocation("clean"))
    }

    fn summary(&self, envelope: &Value) -> String {
        self.text(envelope, &Map::new())
    }

    /// The error's message and hint, each item's path it names past
    /// [`SHOWN`] shown by its start and its end: clean's failures name the
    /// items' paths, one inside another or one directory twice, which are
    /// the paths the call sent.
    fn failure_text(&self, envelope: &Value, arguments: &Map<String, Value>) -> String {
        let paths: Vec<&str> = arguments
            .get("items")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter_map(|item| item["path"].as_str())
            .collect();
        error_text_naming(envelope, &|message| capped(message, &paths))
    }

    /// A move's counts; a dry run's, with the paths the call named, as many
    /// as fit, and what to do before a call that moves them. A dry run's
    /// plan past the budget is in a file, which the text names after them.
    fn text(&self, envelope: &Value, arguments: &Map<String, Value>) -> String {
        let paths: Vec<&str> = arguments
            .get("items")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter_map(|item| item["path"].as_str())
            .collect();
        let dry_run = arguments.get("dry_run").and_then(Value::as_bool) != Some(false);
        if let Some(spill) = envelope.get("spilled") {
            if !dry_run {
                return spilled_text(spill);
            }
            let count = spill["rows"].as_u64().unwrap_or(paths.len() as u64);
            let tail = format!(
                ". The plan, with each item's bytes, is in {} ({} bytes)",
                spill["path"].as_str().unwrap_or("a file"),
                spill["bytes"]
            );
            return dry_run_text(&would_move(count, None), &paths, &tail);
        }
        let result = &envelope["result"];
        let plan = &result["plan"];
        let count = plan["items"].as_array().map_or(0, Vec::len) as u64;
        if result["trashed_count"].as_u64().is_some_and(|n| n > 0) {
            let plural = if count == 1 { "" } else { "s" };
            return format!(
                "Moved {} item{plural} to the Trash, {} bytes on disk (freed once it is emptied); \
                 the saved scans still hold them",
                result["trashed_count"], result["trashed_bytes"]
            );
        }
        let bytes = format!(
            "{} bytes on disk, {} freed once it is emptied",
            plan["total_allocated_bytes"], plan["total_frees_bytes"]
        );
        dry_run_text(&would_move(count, Some(&bytes)), &paths, "")
    }
}

/// Refuses item `at` unless its `path` is `named`, the path its handle
/// names, byte for byte. One whose handle names a path that is not UTF-8,
/// which a tool call cannot spell, is refused for a terminal.
fn named_by_its_handle(at: usize, item: &Value, named: &[u8]) -> Result<(), Refusal> {
    // The schema makes it required.
    let Some(sent) = item["path"].as_str() else {
        return Err(Refusal {
            code: "usage",
            message: format!("items[{at}] needs path, the path its handle names"),
            hint: SPELLED.to_owned(),
        });
    };
    if std::str::from_utf8(named).is_err() {
        return Err(Refusal {
            code: "refused_path",
            message: format!(
                "items[{at}].path {} cannot name its entry: the path its handle names is not \
                 UTF-8, which a tool call cannot spell",
                quoted(sent)
            ),
            hint: "Ask the person to remove it with duscope clean in a terminal, or in duscope \
                   view"
                .to_owned(),
        });
    }
    if sent.as_bytes() != named {
        return Err(Refusal {
            code: "usage",
            message: format!(
                "items[{at}].path {} is not the path its handle names, so nothing was planned",
                quoted(sent)
            ),
            hint: SPELLED.to_owned(),
        });
    }
    Ok(())
}

/// `sent`, quoted with its control characters, quotes and backslashes
/// escaped; past [`SHOWN`] characters as the text block writes it, its start
/// and its end around an ellipsis, cut between two of its characters, which
/// tell it apart, so that a refusal's reason and hint are never cut from the
/// text block.
fn quoted(sent: &str) -> String {
    let whole = format!("{sent:?}");
    if written(&whole) <= SHOWN {
        return whole;
    }
    let chars: Vec<char> = sent.chars().collect();
    let half = (SHOWN - written("\"…\"")) / 2;
    let start = fitting(chars.iter().copied(), half);
    let end = fitting(chars.iter().rev().copied(), half);
    let start = format!("{:?}", chars[..start].iter().collect::<String>());
    let end = format!(
        "{:?}",
        chars[chars.len() - end..].iter().collect::<String>()
    );
    // Each without the quote on the ellipsis's side.
    format!("{}…{}", &start[..start.len() - 1], &end[1..])
}

/// How many of `chars` take at most `most` characters in the text block,
/// each escaped as a quoted string escapes it.
fn fitting(chars: impl Iterator<Item = char>, most: usize) -> usize {
    let mut used = 0;
    chars
        .take_while(|&c| {
            let one = format!("{:?}", c.to_string());
            used += written(&one[1..one.len() - 1]);
            used <= most
        })
        .count()
}

/// The characters `text` takes in the text block, as a client counts them:
/// as it is shown to people ([`one_line`]), then as JSON writes that.
fn written(text: &str) -> usize {
    fit::written(&one_line(text), Count::Utf16)
}

/// `message` with each of `paths` it names that takes more than [`SHOWN`]
/// characters as the text block writes it shown by its start and its end
/// ([`quoted`]), so that a message naming one or two of them keeps its reason
/// and its hint within the block; one within the cap stays as it is. Where
/// two of them start at one place, the longer is taken, so that a path is
/// never read as the directory above it followed by text.
fn capped(message: &str, paths: &[&str]) -> String {
    let long: Vec<&str> = paths
        .iter()
        .copied()
        .filter(|path| written(path) > SHOWN)
        .collect();
    if long.is_empty() {
        return message.to_owned();
    }
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(c) = rest.chars().next() {
        let here = long
            .iter()
            .filter(|path| rest.starts_with(**path))
            .max_by_key(|path| path.len());
        let taken = match here {
            Some(path) => {
                out.push_str(&quoted(path));
                path.len()
            }
            None => {
                out.push(c);
                c.len_utf8()
            }
        };
        rest = &rest[taken..];
    }
    out
}

/// What a refused item's path should have been.
const SPELLED: &str = "Call duscope_delete with each item's path exactly as duscope_explain gave \
                       it with the handle (its query.path), byte for byte";

/// The start of a dry run's text: how many items would move, and `bytes`.
fn would_move(count: u64, bytes: Option<&str>) -> String {
    let plural = if count == 1 { "" } else { "s" };
    match bytes {
        Some(bytes) => format!("Dry run: {count} item{plural} would move to the Trash, {bytes}"),
        None => format!("Dry run: {count} item{plural} would move to the Trash"),
    }
}

/// A dry run's text: `head`; the first of `paths`, whole, as many as fit
/// within [`TEXT_CHARS`] as the text block writes them and at most
/// [`NAMED`], and how many more; [`ASK`]; then `tail`. Each path is quoted
/// with its control characters, quotes and backslashes escaped, so that one
/// name cannot pass for two; the text block then shows each backslash
/// doubled, which the fit counts, so the sentences around the paths are
/// never cut.
fn dry_run_text(head: &str, paths: &[&str], tail: &str) -> String {
    let compose =
        |shown: usize| format!("{head}; nothing moved.{} {ASK}{tail}", names(paths, shown));
    (0..=paths.len().min(NAMED))
        .rev()
        .map(compose)
        .find(|text| written(text) <= TEXT_CHARS)
        .unwrap_or_else(|| compose(0))
}

/// The sentence naming the first `shown` of `paths`, and how many more; none
/// for no paths.
fn names(paths: &[&str], shown: usize) -> String {
    let quoted: Vec<String> = paths[..shown]
        .iter()
        .map(|path| format!("{path:?}"))
        .collect();
    let more = paths.len() - shown;
    match (quoted.as_slice(), more) {
        ([], 0) => String::new(),
        ([], 1) => " Its path is too long to name here; the plan names it.".to_owned(),
        ([], _) => " Their paths are too long to name here; the plan names them.".to_owned(),
        ([one], 0) => format!(" It is {one}."),
        ([first @ .., last], 0) => format!(" They are {} and {last}.", first.join(", ")),
        (all, more) => format!(" They are {} and {more} more.", all.join(", ")),
    }
}

/// The refusal a handle that will not verify, or a key that will not open,
/// answers with: the code the verb would have used.
fn handle_refusal(error: &CoreError) -> Refusal {
    let (code, hint) = match error {
        CoreError::HandleExpired | CoreError::HandleInvalid(_) => (
            if matches!(error, CoreError::HandleExpired) {
                "handle_expired"
            } else {
                "handle_invalid"
            },
            "Call duscope_explain again for a fresh handle",
        ),
        _ => (
            "io_error",
            "Fix the index directory's handle.key, then call duscope_explain again",
        ),
    };
    Refusal {
        code,
        message: error.to_string(),
        hint: hint.to_owned(),
    }
}
