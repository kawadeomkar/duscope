//! Which format a command writes, and the machine formats' writers:
//! compact JSON, `ndjson` lines, `--plain` records, the error envelope, and
//! stdout itself.
//!
//! A `--plain` field is written as people are shown text ([`printable`]),
//! wherever it goes and whatever chose the format: read as UTF-8, a byte
//! that is not shown as U+FFFD; a control character (a tab and a newline
//! among them), a bidirectional formatting character, a zero-width space or
//! joiner, or a line or paragraph separator as `\x` and its code point in
//! hex; and a backslash as `\\`. So a field holds no tab or newline, a
//! record splits on its tabs into its fields, and no field drives a terminal
//! that shows it. The exact bytes of a name are in `--json` (`name_raw`,
//! `path_raw`).
//!
//! The decision, first match wins: an explicit flag; `DUSCOPE_FORMAT`; an
//! agent's environment (`CLAUDECODE`, `CODEX_THREAD_ID`/`CODEX_VERSION`,
//! `GEMINI_CLI`: JSON); `CI` (plain); a terminal (the verb's human format);
//! plain. A terminal alone is not enough: Codex CLI and Gemini CLI run
//! commands in a pseudo-terminal.

use std::borrow::Cow;
use std::ffi::OsString;
use std::io::{self, Write};

use duscope_core::envelope::{
    Envelope, ErrorEnvelope, ErrorObject, Listing, NdjsonLine, SCHEMA_VERSION, Tool,
};
use serde::Serialize;

use super::Format;
use super::table::{printable, quoted};
use crate::verbs::{Exit, Failure};

/// The environment the decisions read, captured once.
// One field per variable the decisions read.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvVars {
    /// `DUSCOPE_FORMAT`, when set.
    pub duscope_format: Option<String>,
    /// An agent's variable is set.
    pub agent: bool,
    /// `CI` is set (and not `0` or `false`).
    pub ci: bool,
    /// `NO_COLOR` is set and not empty.
    pub no_color: bool,
    /// `CLICOLOR_FORCE` or `FORCE_COLOR` asks for colour.
    pub force_color: bool,
    /// `TERM=dumb`.
    pub term_dumb: bool,
}

/// The variables an agent's shell sets: Claude Code, Codex CLI, Gemini CLI.
const AGENT_VARS: [&str; 4] = [
    "CLAUDECODE",
    "CODEX_THREAD_ID",
    "CODEX_VERSION",
    "GEMINI_CLI",
];

impl EnvVars {
    /// Reads the variables through `get` (`std::env::var_os` in the
    /// binary).
    pub fn read(get: impl Fn(&str) -> Option<OsString>) -> EnvVars {
        let value = |name: &str| get(name).map(|v| v.to_string_lossy().into_owned());
        let present = |name: &str| value(name).is_some_and(|v| !v.is_empty());
        let on =
            |name: &str| value(name).is_some_and(|v| !matches!(v.as_str(), "" | "0" | "false"));
        EnvVars {
            duscope_format: value("DUSCOPE_FORMAT").filter(|v| !v.is_empty()),
            agent: AGENT_VARS.iter().any(|name| present(name)),
            ci: on("CI"),
            no_color: present("NO_COLOR"),
            force_color: on("CLICOLOR_FORCE") || on("FORCE_COLOR"),
            term_dumb: value("TERM").as_deref() == Some("dumb"),
        }
    }
}

/// The format: `explicit` from the flags, `human` the verb's format for a
/// terminal. A `DUSCOPE_FORMAT` that names no format is an error.
pub fn decide(
    explicit: Option<Format>,
    env: &EnvVars,
    stdout_tty: bool,
    human: Format,
) -> Result<Format, String> {
    if let Some(format) = explicit {
        return Ok(format);
    }
    if let Some(name) = &env.duscope_format {
        return Format::from_name(name).ok_or_else(|| {
            format!(
                "DUSCOPE_FORMAT={} is not a format: use json, plain, table, treemap or ndjson",
                quoted(name)
            )
        });
    }
    Ok(if env.agent {
        Format::Json
    } else if env.ci {
        Format::Plain
    } else if stdout_tty {
        human
    } else {
        Format::Plain
    })
}

/// One JSON value, compact (DEL and C1 as `\u` escapes, as every writer of
/// JSON writes them: [`duscope_core::envelope::json`]), and a newline.
pub fn json(out: &mut dyn Write, value: &impl Serialize) -> io::Result<()> {
    duscope_core::envelope::json::to_writer(&mut *out, value).map_err(io::Error::from)?;
    out.write_all(b"\n")
}

/// The `ndjson` lines of an envelope.
pub fn ndjson<T: Serialize>(out: &mut dyn Write, envelope: &Envelope<T>) -> io::Result<()> {
    let mut line = |value: &NdjsonLine<'_, T>| json(out, value);
    line(&NdjsonLine::Scan {
        schema_version: envelope.schema_version,
        tool: envelope.tool,
        scan: &envelope.scan,
        query: &envelope.query,
    })?;
    for entry in &envelope.entries {
        line(&NdjsonLine::Entry(entry))?;
    }
    line(&NdjsonLine::End {
        returned_count: envelope.returned_count,
        total_count: envelope.total_count,
        warnings: &envelope.warnings,
    })
}

/// [`ndjson`] of `envelope` with `rows` for its entries, each row written
/// as it comes and none held: the header line, a line per row, and the
/// trailer, whose `returned_count` is the rows written. `settle` runs after
/// the last row; an error from it ends the lines there, without the
/// trailer. The envelope's own entries are not read.
pub fn ndjson_rows<T, R: Serialize>(
    out: &mut dyn Write,
    envelope: &Envelope<T>,
    rows: impl IntoIterator<Item = R>,
    settle: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let header: NdjsonLine<'_, R> = NdjsonLine::Scan {
        schema_version: envelope.schema_version,
        tool: envelope.tool,
        scan: &envelope.scan,
        query: &envelope.query,
    };
    json(out, &header)?;
    let mut returned = 0u64;
    for row in rows {
        json(out, &NdjsonLine::Entry(&row))?;
        returned += 1;
    }
    settle()?;
    let trailer: NdjsonLine<'_, R> = NdjsonLine::End {
        returned_count: returned,
        total_count: envelope.total_count,
        warnings: &envelope.warnings,
    };
    json(out, &trailer)
}

/// The `ndjson` lines of a listing of saved scans.
pub fn ndjson_listing<T: Serialize>(out: &mut dyn Write, listing: &Listing<T>) -> io::Result<()> {
    let mut line = |value: &NdjsonLine<'_, T>| json(out, value);
    line(&NdjsonLine::Listing {
        schema_version: listing.schema_version,
        tool: listing.tool,
        query: &listing.query,
    })?;
    for entry in &listing.entries {
        line(&NdjsonLine::Entry(entry))?;
    }
    line(&NdjsonLine::End {
        returned_count: listing.returned_count,
        total_count: listing.total_count,
        warnings: &listing.warnings,
    })
}

/// `--plain`: one record per row, fields tab-separated, each record ended
/// by a newline or, with `-0`, a NUL; with `header`, the fields' names
/// first.
pub fn plain<'a>(
    out: &mut dyn Write,
    fields: &[&str],
    rows: impl Iterator<Item = Vec<Cow<'a, [u8]>>>,
    null: bool,
    header: bool,
) -> io::Result<()> {
    if header {
        heading(out, fields, null)?;
    }
    for row in rows {
        record(out, &row, null)?;
    }
    Ok(())
}

/// `--header`'s record: the fields' `names`, each written as a field is.
pub fn heading(out: &mut dyn Write, names: &[&str], null: bool) -> io::Result<()> {
    let names: Vec<Cow<'_, [u8]>> = names
        .iter()
        .map(|name| Cow::Borrowed(name.as_bytes()))
        .collect();
    record(out, &names, null)
}

/// One `--plain` record: its fields tab-separated, each written as people
/// are shown text (the module's rule), ended by a newline or, with `null`,
/// a NUL.
pub fn record(out: &mut dyn Write, fields: &[Cow<'_, [u8]>], null: bool) -> io::Result<()> {
    for (i, field) in fields.iter().enumerate() {
        if i > 0 {
            out.write_all(b"\t")?;
        }
        // Numbers, times, kinds and most paths: printable ASCII, as it is.
        if field
            .iter()
            .all(|&b| matches!(b, b' '..=b'~') && b != b'\\')
        {
            out.write_all(field)?;
        } else {
            out.write_all(printable(&String::from_utf8_lossy(field)).as_bytes())?;
        }
    }
    out.write_all(if null { b"\0" } else { b"\n" })
}

/// The error envelope of a failure.
pub fn error_envelope(failure: &Failure) -> ErrorEnvelope {
    // Whether running the command again may succeed, and who can fix it.
    let (retryable, fixable_by) = match failure.code {
        "io_error" | "deadline_exceeded" | "sql_timeout" | "index_write_failed" => (true, "user"),
        "permission_denied"
        | "confirmation_required"
        | "expectation_mismatch"
        | "trash_unavailable"
        | "untrusted_index"
        | "not_compiled"
        | "index_corrupt"
        | "index_version_mismatch" => (false, "user"),
        "not_available" => (false, "none"),
        _ => (false, "agent"),
    };
    let fixable_by = failure.fixable_by.unwrap_or(fixable_by);
    ErrorEnvelope {
        ok: false,
        schema_version: SCHEMA_VERSION,
        tool: Tool::CURRENT,
        error: ErrorObject {
            code: failure.code,
            message: failure.message.clone(),
            hint: failure.hint.clone(),
            retryable,
            fixable_by,
        },
    }
}

/// Writes to stdout through a buffer. A closed pipe (`duscope … | head`)
/// ends the output quietly with success.
pub fn emit(write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> Result<(), Failure> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    let written = write(&mut out).and_then(|()| out.flush());
    quiet_on_broken_pipe(written)
}

/// A write's result: success, also when the reader went away.
pub fn quiet_on_broken_pipe(result: io::Result<()>) -> Result<(), Failure> {
    match result {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot write the output: {e}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::io;

    use super::{
        EnvVars, Format, decide, error_envelope, json, plain, quiet_on_broken_pipe, record,
    };
    use crate::verbs::{Exit, Failure};

    fn env(vars: &[(&str, &str)]) -> EnvVars {
        let map: HashMap<String, OsString> = vars
            .iter()
            .map(|&(k, v)| (k.to_owned(), OsString::from(v)))
            .collect();
        EnvVars::read(|name| map.get(name).cloned())
    }

    #[test]
    fn p1_cli_02_the_format_decision_follows_its_precedence() {
        let table = Format::Table;
        let decide =
            |explicit, vars: &[(&str, &str)], tty| decide(explicit, &env(vars), tty, table);
        // An explicit flag beats everything.
        let all = [
            ("DUSCOPE_FORMAT", "plain"),
            ("CLAUDECODE", "1"),
            ("CI", "true"),
        ];
        assert_eq!(decide(Some(Format::Ndjson), &all, true), Ok(Format::Ndjson));
        // DUSCOPE_FORMAT beats the agent, CI and the terminal.
        assert_eq!(decide(None, &all, true), Ok(Format::Plain));
        assert_eq!(
            decide(
                None,
                &[("DUSCOPE_FORMAT", "table"), ("CLAUDECODE", "1")],
                false
            ),
            Ok(Format::Table)
        );
        assert!(decide(None, &[("DUSCOPE_FORMAT", "yaml")], true).is_err());
        // Each agent's variable selects JSON, on a terminal too.
        for agent in [
            "CLAUDECODE",
            "CODEX_THREAD_ID",
            "CODEX_VERSION",
            "GEMINI_CLI",
        ] {
            assert_eq!(
                decide(None, &[(agent, "1"), ("CI", "1")], true),
                Ok(Format::Json)
            );
        }
        // CI selects plain; CI=false and CI=0 do not.
        assert_eq!(decide(None, &[("CI", "true")], true), Ok(Format::Plain));
        assert_eq!(decide(None, &[("CI", "false")], true), Ok(Format::Table));
        assert_eq!(decide(None, &[("CI", "0")], true), Ok(Format::Table));
        // Then the terminal.
        assert_eq!(decide(None, &[], true), Ok(Format::Table));
        assert_eq!(decide(None, &[], false), Ok(Format::Plain));
        // An empty variable is not set.
        assert_eq!(decide(None, &[("CLAUDECODE", "")], true), Ok(Format::Table));
    }

    #[test]
    fn p1_cli_01_a_closed_pipe_is_success() {
        let broken = Err(io::Error::from(io::ErrorKind::BrokenPipe));
        assert_eq!(quiet_on_broken_pipe(broken), Ok(()));
        let other = Err(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(quiet_on_broken_pipe(other).unwrap_err().exit, Exit::Runtime);
    }

    #[test]
    fn p1_cli_02_the_error_envelope_carries_the_error_object() {
        let failure = Failure::new(Exit::NotFound, "scan_not_found", "/nope does not exist")
            .hint("Check the path");
        let json = serde_json::to_value(error_envelope(&failure)).unwrap();
        assert_eq!(json["ok"], false);
        assert_eq!(json["tool"]["name"], "duscope");
        assert_eq!(
            json["error"],
            serde_json::json!({
                "code": "scan_not_found",
                "message": "/nope does not exist",
                "hint": "Check the path",
                "retryable": false,
                "fixable_by": "agent",
            })
        );
        let json = serde_json::to_value(error_envelope(&Failure::new(
            Exit::Permission,
            "permission_denied",
            "no",
        )))
        .unwrap();
        assert_eq!(json["error"]["hint"], serde_json::Value::Null);
        assert_eq!(json["error"]["fixable_by"], "user");
    }

    #[test]
    fn p5_cli_13_every_plain_field_shows_its_escapes() {
        // A CSI, C1's CSI (UTF-8), DEL, a right-to-left override, a
        // zero-width space, a line separator, a tab, a newline, NUL, a
        // backslash before what reads as an escape, and a byte that is not
        // UTF-8.
        let name: &[u8] =
            b"a\x1b[31m\xc2\x9b\x7f\xe2\x80\xae\xe2\x80\x8b\xe2\x80\xa8\t\n\0\\x1b\xffz";
        let shown = "a\\x1b[31m\\x9b\\x7f\\x202e\\x200b\\x2028\\x09\\x0a\\x00\\\\x1b\u{fffd}z";
        // Every field, not only the last, and the same with -0.
        let fields = [
            Cow::Borrowed(name),
            Cow::Borrowed(&b"1024"[..]),
            Cow::Borrowed(name),
        ];
        for (null, end) in [(false, "\n"), (true, "\0")] {
            let mut out = Vec::new();
            record(&mut out, &fields, null).unwrap();
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("{shown}\t1024\t{shown}{end}")
            );
        }
        // The heading line escapes each name as a value is: query's are the
        // statement's.
        let mut out = Vec::new();
        plain(
            &mut out,
            &["path", "a\tb\\"],
            std::iter::empty(),
            false,
            true,
        )
        .unwrap();
        assert_eq!(out, b"path\ta\\x09b\\\\\n");
        // What needs no escape is written as it is: numbers, times, paths of
        // printable ASCII, accents, wide characters, an emoji with its
        // presentation selector, an empty field.
        for field in [
            "2036-12-31T22:58:02Z",
            "/Users/a b/c-d_e.txt",
            "Beyonce\u{301} résumé 写真 \u{2764}\u{fe0f}",
            "",
        ] {
            let mut out = Vec::new();
            record(&mut out, &[Cow::Borrowed(field.as_bytes())], false).unwrap();
            assert_eq!(out, [field.as_bytes(), b"\n"].concat(), "{field:?}");
        }
    }

    #[test]
    fn p5_cli_13_a_refused_duscope_format_is_quoted_as_people_are_shown_text() {
        // The message names the value between double quotes, as it is: the
        // line on stderr shows it by the one rule, once, ESC as `\x1b` and
        // a backslash doubled, never Rust's `\u{1b}`.
        let vars = env(&[("DUSCOPE_FORMAT", "ya\u{1b}[31m\\ml")]);
        let refused = decide(None, &vars, true, Format::Table).unwrap_err();
        assert_eq!(
            crate::out::table::printable(&refused),
            "DUSCOPE_FORMAT=\"ya\\x1b[31m\\\\ml\" is not a format: use json, plain, table, \
             treemap or ndjson"
        );
    }

    #[test]
    fn p5_cli_13_a_printable_field_with_a_backslash_shows_it_doubled() {
        // Printable ASCII but for nothing else than a backslash: the one
        // character that keeps such a field from being written as it is.
        for (field, shown) in [
            ("a\\b", "a\\\\b"),
            ("\\", "\\\\"),
            ("/tmp/x/\\", "/tmp/x/\\\\"),
            ("\\x1b", "\\\\x1b"),
        ] {
            let mut out = Vec::new();
            record(&mut out, &[Cow::Borrowed(field.as_bytes())], false).unwrap();
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("{shown}\n"),
                "{field:?}"
            );
        }
    }

    #[test]
    fn p5_core_29_a_json_line_and_the_error_envelope_write_del_and_c1_as_u_escapes() {
        // DEL and C1 at a string's ends and beside the characters JSON
        // escapes itself, in a key and a value.
        let value = serde_json::json!({"\u{9b}k": "\u{7f}\"\u{80}\n\u{9f}\\\u{7f}"});
        let mut out = Vec::new();
        json(&mut out, &value).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"\\u009bk\":\"\\u007f\\\"\\u0080\\n\\u009f\\\\\\u007f\"}\n"
        );
        // The error envelope an MCP tool's refusal carries, as written.
        let failure = Failure::new(Exit::Usage, "usage", "a\u{9b}2J\u{7f}b");
        let written = crate::out::error_json(&failure);
        assert!(
            written.contains("\"message\":\"a\\u009b2J\\u007fb\""),
            "{written}"
        );
    }
}
