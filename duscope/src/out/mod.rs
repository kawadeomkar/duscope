//! The output layer, and the only module that writes to stdout: which
//! format and colours a command uses, how sizes and times read, and each
//! format's writer.
//!
//! In the machine formats (`--json`, `--plain`, `--format ndjson`) nothing
//! but the payload reaches stdout; footers and warnings go to stderr.

mod args;
mod color;
mod fields;
mod file;
mod format;
mod spill;
mod table;
mod units;

use std::borrow::Cow;
use std::cell::RefCell;
use std::io::{IsTerminal, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use duscope_core::envelope::{
    ByTypeEntry, CacheEntry, CheckedEntry, CleanEnvelope, DiffEntry, DiffEnvelope, DiffTotals,
    Envelope, ErrorEnvelope, Listing, ObjectEnvelope, ProjectEntry, PrunedEntry, SavedScanEntry,
    ScanErrorEntry, SqlQueryBlock, SqlResult, SqlValue, StaleEntry, TopEntry, TreeEntry, Warning,
    json,
};
use serde::Serialize;

pub use args::{ColorWhen, FormatArg, OutputArgs};
pub use fields::Fields;
pub(crate) use file::hold_descriptor;
pub use spill::{DEFAULT_MAX_CHARS, is_served_spill_name, is_spill_name, open_own};

/// A floating-point value as the JSON writes it (`3.0`, `1e300`); empty
/// for one the JSON writes as null.
fn real(x: f64) -> String {
    serde_json::Number::from_f64(x).map_or_else(String::new, |n| n.to_string())
}

/// Writes `bytes` to stdout as they are (the treemap's escapes and
/// cells); a closed pipe ends the output quietly.
pub fn emit_bytes(bytes: &[u8]) -> Result<(), Failure> {
    emit(|out| out.write_all(bytes))
}
pub use units::{Units, iso8601, thousands};

use crate::cli::TreemapWhen;
use crate::verbs::{Exit, Failure};
use format::{EnvVars, emit};
pub use table::printable;

/// A format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// The treemap (`scan` on a terminal).
    Treemap,
    /// Tables for people.
    Table,
    /// Tab-separated records.
    Plain,
    /// The JSON envelope, compact.
    Json,
    /// One JSON object per line.
    Ndjson,
}

impl Format {
    /// The format `DUSCOPE_FORMAT` names.
    fn from_name(name: &str) -> Option<Format> {
        Some(match name {
            "treemap" => Format::Treemap,
            "table" => Format::Table,
            "plain" => Format::Plain,
            "json" => Format::Json,
            "ndjson" => Format::Ndjson,
            _ => return None,
        })
    }
}

impl From<FormatArg> for Format {
    fn from(arg: FormatArg) -> Format {
        match arg {
            FormatArg::Treemap => Format::Treemap,
            FormatArg::Table => Format::Table,
            FormatArg::Plain => Format::Plain,
            FormatArg::Json => Format::Json,
            FormatArg::Ndjson => Format::Ndjson,
            // One verb's own: a machine format, its payload alone on stdout.
            FormatArg::Ncdu
            | FormatArg::Gpscan
            | FormatArg::Qdirstat
            | FormatArg::Csv
            | FormatArg::Gdu
            | FormatArg::Svg
            | FormatArg::Png => Format::Plain,
        }
    }
}

/// How this command writes its result.
#[derive(Debug, Clone, PartialEq, Eq)]
// The flags' switches.
#[allow(clippy::struct_excessive_bools)]
pub struct Output {
    /// The format.
    pub format: Format,
    /// Whether what people read is coloured.
    pub color: bool,
    /// How sizes read for people.
    pub units: Units,
    /// `-0`: `--plain` records end with NUL.
    pub null: bool,
    /// `--header`: `--plain` starts with the field names.
    pub header: bool,
    /// `-q`: no warnings on stderr.
    pub quiet: bool,
    /// `--fields`, `--detail`.
    pub fields: Option<Fields>,
    /// `-o FILE`: where the output goes instead of stdout.
    pub file: Option<PathBuf>,
    /// `--max-chars`: a longer JSON envelope is spilled; 0 never is.
    pub max_chars: usize,
    /// Where a spilled envelope goes: the index directory's `out/`.
    pub spill_dir: Option<PathBuf>,
    /// Where what would go to stdout goes instead, for a verb an MCP tool
    /// runs (`None`: stdout).
    pub capture: Option<Capture>,
}

/// What a verb run for an MCP tool writes, in place of stdout.
pub type Capture = Rc<RefCell<Vec<u8>>>;

impl Output {
    /// Decides from the flags, the environment and whether stdout is a
    /// terminal. `treemap` is `scan`'s `--treemap`, `None` for the other
    /// verbs, whose terminal format is a table.
    pub fn decide(args: &OutputArgs, treemap: Option<TreemapWhen>) -> Result<Output, Failure> {
        let env = EnvVars::read(|name| std::env::var_os(name));
        // A file is no terminal: -o decides as a pipe does, without colour.
        let tty = std::io::stdout().is_terminal() && args.output.is_none();
        Output::decide_with(args, treemap, &env, tty)
    }

    fn decide_with(
        args: &OutputArgs,
        treemap: Option<TreemapWhen>,
        env: &EnvVars,
        tty: bool,
    ) -> Result<Output, Failure> {
        let explicit = if args.json {
            Some(Format::Json)
        } else if args.plain {
            Some(Format::Plain)
        } else if let Some(format) = args.format {
            Some(format.into())
        } else {
            match treemap {
                Some(TreemapWhen::Always | TreemapWhen::Pixels) => Some(Format::Treemap),
                _ => None,
            }
        };
        // The configuration file's format stands in for the terminal test,
        // below the environment's choice.
        let explicit = explicit.or_else(|| {
            let env_decides = env.duscope_format.is_some() || env.agent || env.ci;
            args.configured.filter(|_| !env_decides).map(Format::from)
        });
        let human = match treemap {
            Some(TreemapWhen::Never) | None => Format::Table,
            Some(_) => Format::Treemap,
        };
        let format = match format::decide(explicit, env, tty, human)
            .map_err(|message| Failure::new(Exit::Usage, "usage", message))?
        {
            // Only scan draws a treemap; the list verbs show their table.
            Format::Treemap if treemap.is_none() => Format::Table,
            format => format,
        };
        let color = if args.no_color {
            Some(ColorWhen::Never)
        } else {
            args.color
        };
        Ok(Output {
            format,
            color: color::decide(color, env, tty),
            units: Units {
                si: args.si,
                bytes: args.bytes,
            },
            null: args.null,
            header: args.header,
            quiet: args.quiet,
            fields: Fields::from_flags(args.fields.as_deref(), args.detail),
            file: args.output.clone(),
            max_chars: args.max_chars.unwrap_or(spill::DEFAULT_MAX_CHARS),
            spill_dir: None,
            capture: None,
        })
    }

    /// The JSON format a command line clap refused asked for, `--json` or
    /// `--format ndjson`, through its own flags as far as they can be read
    /// or through the environment: its usage error is then the error
    /// envelope, in that format.
    pub fn json_requested(args: &[String]) -> Option<Format> {
        // The flags rank as the decision ranks them: --json, then --plain,
        // then --format.
        let (mut json, mut plain, mut format) = (false, false, None);
        let mut args = args.iter().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--" => break,
                "--json" => json = true,
                "--plain" => plain = true,
                "--format" => format = args.next().and_then(|v| Format::from_name(v)),
                _ => {
                    if let Some(name) = arg.strip_prefix("--format=") {
                        format = Format::from_name(name);
                    }
                }
            }
        }
        let explicit = if json {
            Some(Format::Json)
        } else if plain {
            Some(Format::Plain)
        } else {
            format
        };
        let env = EnvVars::read(|name| std::env::var_os(name));
        let tty = std::io::stdout().is_terminal();
        format::decide(explicit, &env, tty, Format::Table)
            .ok()
            .filter(|format| matches!(format, Format::Json | Format::Ndjson))
    }

    /// Whether the format is for machines: JSON, `ndjson` or plain.
    pub fn is_machine(&self) -> bool {
        matches!(self.format, Format::Plain | Format::Json | Format::Ndjson)
    }

    /// Whether failures are written as the JSON error envelope.
    pub fn is_json(&self) -> bool {
        matches!(self.format, Format::Json | Format::Ndjson)
    }

    /// Whether a list's rows are written as they are built, none held
    /// ([`Output::list_rows`]): `ndjson` and `--plain`, whose rows stand
    /// alone. JSON is one object, which `--max-chars` measures whole, and a
    /// table sizes its columns from every row.
    pub fn streams(&self) -> bool {
        matches!(self.format, Format::Ndjson | Format::Plain)
    }
}

/// A row a list verb prints.
pub trait Row: Serialize + duscope_core::envelope::Fields {
    /// `--plain`'s fields, in order, as `--header` names them.
    const FIELDS: &'static [&'static str];
    /// The table's column headings. Every column but the last is
    /// right-aligned; the last is the path, unpadded.
    const COLUMNS: &'static [&'static str];
    /// The fields' values as `--plain` writes them: bytes as integers,
    /// paths raw.
    fn plain(&self) -> Vec<Cow<'_, [u8]>>;
    /// The table's cells, sizes in `size_kind` (`allocated` or `apparent`).
    fn cells(&self, units: Units, size_kind: &str) -> Vec<String>;
}

impl Row for TopEntry {
    const FIELDS: &'static [&'static str] = &[
        "allocated_bytes",
        "apparent_bytes",
        "file_count",
        "dir_count",
        "max_mtime",
        "kind",
        "path",
    ];
    const COLUMNS: &'static [&'static str] = &["Size", "%", "Files", "Path"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        let number = |n: u64| Cow::Owned(n.to_string().into_bytes());
        vec![
            number(self.allocated_bytes),
            number(self.apparent_bytes),
            number(self.file_count),
            number(self.dir_count),
            Cow::Borrowed(self.max_mtime.as_bytes()),
            Cow::Borrowed(self.kind.as_bytes()),
            Cow::Borrowed(&self.path_bytes),
        ]
    }

    fn cells(&self, units: Units, size_kind: &str) -> Vec<String> {
        let size = if size_kind == "apparent" {
            self.apparent_bytes
        } else {
            self.allocated_bytes
        };
        vec![
            units.size(size),
            format!("{:.1}%", self.pct_of_root),
            thousands(self.file_count),
            printable(&self.path).into_owned(),
        ]
    }
}

impl Row for TreeEntry {
    const FIELDS: &'static [&'static str] = &[
        "allocated_bytes",
        "apparent_bytes",
        "pct_of_parent",
        "depth",
        "kind",
        "path",
    ];
    const COLUMNS: &'static [&'static str] = &["Size", "%", "Path"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        let text = |s: String| Cow::Owned(s.into_bytes());
        vec![
            text(self.allocated_bytes.to_string()),
            text(self.apparent_bytes.to_string()),
            text(format!("{:.1}", self.pct_of_parent)),
            text(self.depth.to_string()),
            Cow::Borrowed(self.kind.as_bytes()),
            Cow::Borrowed(&self.path_bytes),
        ]
    }

    fn cells(&self, units: Units, size_kind: &str) -> Vec<String> {
        let size = if size_kind == "apparent" {
            self.apparent_bytes
        } else {
            self.allocated_bytes
        };
        // The root by its path, everything under it by name, indented.
        let label = if self.depth == 0 {
            self.path.clone()
        } else {
            let slash = if self.kind == "dir" { "/" } else { "" };
            format!("{}{}{slash}", "  ".repeat(self.depth as usize), self.name)
        };
        vec![
            units.size(size),
            format!("{:.1}%", self.pct_of_parent),
            printable(&label).into_owned(),
        ]
    }
}

impl Row for ByTypeEntry {
    const FIELDS: &'static [&'static str] = &[
        "allocated_bytes",
        "apparent_bytes",
        "pct_of_root",
        "file_count",
        "class",
    ];
    const COLUMNS: &'static [&'static str] = &["Size", "%", "Files", "Class"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        let number = |n: u64| Cow::Owned(n.to_string().into_bytes());
        vec![
            number(self.allocated_bytes),
            number(self.apparent_bytes),
            Cow::Owned(format!("{:.1}", self.pct_of_root).into_bytes()),
            number(self.file_count),
            Cow::Borrowed(self.class.as_bytes()),
        ]
    }

    fn cells(&self, units: Units, size_kind: &str) -> Vec<String> {
        let size = if size_kind == "apparent" {
            self.apparent_bytes
        } else {
            self.allocated_bytes
        };
        vec![
            units.size(size),
            format!("{:.1}%", self.pct_of_root),
            thousands(self.file_count),
            self.class.to_owned(),
        ]
    }
}

impl Row for StaleEntry {
    const FIELDS: &'static [&'static str] = &[
        "allocated_bytes",
        "apparent_bytes",
        "mtime",
        "ctime",
        "atime",
        "kind",
        "path",
    ];
    const COLUMNS: &'static [&'static str] = &["Size", "Modified", "Path"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        let number = |n: u64| Cow::Owned(n.to_string().into_bytes());
        vec![
            number(self.allocated_bytes),
            number(self.apparent_bytes),
            Cow::Borrowed(self.mtime.as_bytes()),
            Cow::Borrowed(self.ctime.as_deref().unwrap_or("").as_bytes()),
            Cow::Borrowed(self.atime.as_deref().unwrap_or("").as_bytes()),
            Cow::Borrowed(self.kind.as_bytes()),
            Cow::Borrowed(&self.path_bytes),
        ]
    }

    fn cells(&self, units: Units, size_kind: &str) -> Vec<String> {
        let size = if size_kind == "apparent" {
            self.apparent_bytes
        } else {
            self.allocated_bytes
        };
        vec![
            units.size(size),
            self.mtime.get(..10).unwrap_or(&self.mtime).to_owned(),
            printable(&self.path).into_owned(),
        ]
    }
}

impl Row for CacheEntry {
    const FIELDS: &'static [&'static str] = &[
        "allocated_bytes",
        "apparent_bytes",
        "file_count",
        "max_mtime",
        "regenerable_by",
        "confirmed",
        "cachedir_tag",
        "project_root",
        "path",
    ];
    const COLUMNS: &'static [&'static str] = &["Size", "Modified", "Regenerated by", "Path"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        let number = |n: u64| Cow::Owned(n.to_string().into_bytes());
        let flag = |b: bool| Cow::Borrowed(if b { &b"true"[..] } else { &b"false"[..] });
        vec![
            number(self.allocated_bytes),
            number(self.apparent_bytes),
            number(self.file_count),
            Cow::Borrowed(self.max_mtime.as_bytes()),
            Cow::Borrowed(self.regenerable_by.as_bytes()),
            flag(self.confirmed),
            flag(self.cachedir_tag),
            Cow::Borrowed(&self.project_bytes),
            Cow::Borrowed(&self.path_bytes),
        ]
    }

    fn cells(&self, units: Units, size_kind: &str) -> Vec<String> {
        let size = if size_kind == "apparent" {
            self.apparent_bytes
        } else {
            self.allocated_bytes
        };
        // A name without what confirms it (--loose) says so.
        let path = if self.confirmed {
            printable(&self.path).into_owned()
        } else {
            format!("{} (no marker)", printable(&self.path))
        };
        vec![
            units.size(size),
            self.max_mtime
                .get(..10)
                .unwrap_or(&self.max_mtime)
                .to_owned(),
            self.regenerable_by.to_owned(),
            path,
        ]
    }
}

impl Row for DiffEntry {
    const FIELDS: &'static [&'static str] = &[
        "change",
        "delta_bytes",
        "old_bytes",
        "new_bytes",
        "collapsed_count",
        "kind",
        "path",
    ];
    const COLUMNS: &'static [&'static str] = &["Change", "Delta", "Path"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        let number =
            |n: Option<u64>| Cow::Owned(n.map(|n| n.to_string()).unwrap_or_default().into_bytes());
        vec![
            Cow::Borrowed(self.change.as_bytes()),
            Cow::Owned(self.delta_bytes.to_string().into_bytes()),
            number(self.old_bytes),
            number(self.new_bytes),
            number(self.collapsed_count),
            Cow::Borrowed(self.kind.as_bytes()),
            Cow::Borrowed(&self.path_bytes),
        ]
    }

    fn cells(&self, units: Units, _size_kind: &str) -> Vec<String> {
        let sign = if self.delta_bytes < 0 { "-" } else { "+" };
        let path = match self.collapsed_count {
            Some(n) => format!("{} ({} entries)", printable(&self.path), thousands(n)),
            None => printable(&self.path).into_owned(),
        };
        vec![
            self.change.to_owned(),
            format!("{sign}{}", units.size(self.delta_bytes.unsigned_abs())),
            path,
        ]
    }
}

impl Row for ProjectEntry {
    const FIELDS: &'static [&'static str] = &[
        "allocated_bytes",
        "apparent_bytes",
        "cache_count",
        "max_mtime",
        "project_root",
    ];
    const COLUMNS: &'static [&'static str] = &["Size", "Caches", "Modified", "Project"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        let number = |n: u64| Cow::Owned(n.to_string().into_bytes());
        vec![
            number(self.allocated_bytes),
            number(self.apparent_bytes),
            number(self.cache_count),
            Cow::Borrowed(self.max_mtime.as_bytes()),
            Cow::Borrowed(&self.path_bytes),
        ]
    }

    fn cells(&self, units: Units, size_kind: &str) -> Vec<String> {
        let size = if size_kind == "apparent" {
            self.apparent_bytes
        } else {
            self.allocated_bytes
        };
        // The caches no marker confirms: a CACHEDIR.TAG, an ancestor path
        // (DerivedData) or --loose.
        let project = self
            .project_root
            .as_deref()
            .map_or_else(|| "(no project)".to_owned(), |p| printable(p).into_owned());
        vec![
            units.size(size),
            thousands(self.cache_count),
            self.max_mtime
                .get(..10)
                .unwrap_or(&self.max_mtime)
                .to_owned(),
            project,
        ]
    }
}

impl Row for SavedScanEntry {
    const FIELDS: &'static [&'static str] = &[
        "id",
        "finished_at",
        "entry_count",
        "allocated_bytes",
        "apparent_bytes",
        "root",
    ];
    const COLUMNS: &'static [&'static str] = &["Id", "Finished", "Entries", "Size", "Root"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        let number = |n: u64| Cow::Owned(n.to_string().into_bytes());
        vec![
            Cow::Borrowed(self.id.as_bytes()),
            Cow::Borrowed(self.finished_at.as_bytes()),
            number(self.entry_count),
            number(self.allocated_bytes),
            number(self.apparent_bytes),
            Cow::Borrowed(self.root.as_bytes()),
        ]
    }

    fn cells(&self, units: Units, size_kind: &str) -> Vec<String> {
        let size = if size_kind == "apparent" {
            self.apparent_bytes
        } else {
            self.allocated_bytes
        };
        vec![
            self.short_id.clone(),
            self.finished_at
                .get(..16)
                .unwrap_or(&self.finished_at)
                .replace('T', " "),
            thousands(self.entry_count),
            units.size(size),
            printable(&self.root).into_owned(),
        ]
    }
}

impl Row for PrunedEntry {
    const FIELDS: &'static [&'static str] = &["kind", "size_bytes", "path"];
    const COLUMNS: &'static [&'static str] = &["Kind", "Size", "Path"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        vec![
            Cow::Borrowed(self.kind.as_bytes()),
            Cow::Owned(self.size_bytes.to_string().into_bytes()),
            Cow::Borrowed(self.path.as_bytes()),
        ]
    }

    fn cells(&self, units: Units, _size_kind: &str) -> Vec<String> {
        vec![
            self.kind.to_owned(),
            units.size(self.size_bytes),
            printable(&self.path).into_owned(),
        ]
    }
}

impl Row for CheckedEntry {
    // A field added after a release goes last, so the fields scripts read
    // keep their places.
    const FIELDS: &'static [&'static str] =
        &["id", "quick_check", "index_path", "structurally_stale"];
    const COLUMNS: &'static [&'static str] = &["Id", "Check", "Tree", "Path"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        let stale: &[u8] = if self.structurally_stale {
            b"true"
        } else {
            b"false"
        };
        vec![
            Cow::Borrowed(self.id.as_bytes()),
            Cow::Borrowed(self.quick_check.as_bytes()),
            Cow::Borrowed(self.index_path.as_bytes()),
            Cow::Borrowed(stale),
        ]
    }

    fn cells(&self, _units: Units, _size_kind: &str) -> Vec<String> {
        vec![
            self.id.clone(),
            self.quick_check.to_owned(),
            if self.structurally_stale {
                "changed"
            } else {
                "unchanged"
            }
            .to_owned(),
            printable(&self.index_path).into_owned(),
        ]
    }
}

impl Row for ScanErrorEntry {
    const FIELDS: &'static [&'static str] = &["kind", "errno", "message", "path"];
    const COLUMNS: &'static [&'static str] = &["Kind", "Error", "Path"];

    fn plain(&self) -> Vec<Cow<'_, [u8]>> {
        vec![
            Cow::Borrowed(self.kind.as_bytes()),
            Cow::Owned(self.errno.to_string().into_bytes()),
            Cow::Borrowed(self.message.as_bytes()),
            Cow::Borrowed(&self.path_bytes),
        ]
    }

    fn cells(&self, _units: Units, _size_kind: &str) -> Vec<String> {
        vec![
            self.kind.to_owned(),
            self.message.clone(),
            printable(&self.path).into_owned(),
        ]
    }
}

impl Output {
    /// Writes a one-object answer (`explain`): the envelope under `--json`
    /// and as the one line of `--format ndjson` (`type` `result`),
    /// `plain`'s name and value per line under
    /// `--plain`, `people`'s aligned under the table format. Warnings go in
    /// the envelope under JSON, on stderr otherwise.
    pub fn object<T: Serialize>(
        &self,
        envelope: &ObjectEnvelope<T>,
        plain: &[(&str, Vec<u8>)],
        people: &[(String, String)],
    ) -> Result<(), Failure> {
        let written = match self.format {
            // A verb an MCP tool runs spills it as a list's, past the budget.
            Format::Json if self.capture.is_some() => self.spillable::<()>(
                envelope.ok,
                &[],
                &envelope.warnings,
                envelope.scan.as_ref().and_then(|scan| scan.id.as_deref()),
                envelope.query.command,
                |out| json::to_writer(out, envelope).map_err(std::io::Error::from),
            ),
            Format::Json => self.sink(|out| format::json(out, envelope)),
            Format::Ndjson => self.sink(|out| format::ndjson_answer(out, envelope)),
            Format::Plain => self.sink(|out| {
                for (name, value) in plain {
                    let fields = [Cow::Borrowed(name.as_bytes()), Cow::Borrowed(&value[..])];
                    format::record(out, &fields, self.null)?;
                }
                Ok(())
            }),
            Format::Table | Format::Treemap => {
                let width = people.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
                self.sink(|out| {
                    for (name, value) in people {
                        writeln!(out, "{name:<width$}  {}", printable(value))?;
                    }
                    Ok(())
                })
            }
        };
        if !self.is_json() && !self.quiet {
            warn(&envelope.warnings);
        }
        written
    }

    /// Writes `clean`'s answer: the envelope under `--json` and as the one
    /// line of `--format ndjson`; one line per item under `--plain` (action, refusal reason,
    /// bytes on disk, bytes freed, outcome, path); under the table format the
    /// plan as a table (`table` false leaves it out, when the prompt showed
    /// it already), each item that failed, and `footer`, which the machine
    /// formats write to stderr. Warnings go in the envelope under JSON, on
    /// stderr otherwise.
    pub fn clean(
        &self,
        envelope: &CleanEnvelope,
        footer: &str,
        table: bool,
    ) -> Result<(), Failure> {
        let items = &envelope.result.plan.items;
        let written = match self.format {
            // A verb an MCP tool runs spills it as a list's, past the budget.
            Format::Json if self.capture.is_some() => self.spillable(
                envelope.ok,
                items,
                &envelope.warnings,
                envelope.scan.as_ref().and_then(|scan| scan.id.as_deref()),
                "clean",
                |out| json::to_writer(out, envelope).map_err(std::io::Error::from),
            ),
            Format::Json => self.sink(|out| format::json(out, envelope)),
            Format::Ndjson => self.sink(|out| format::ndjson_answer(out, envelope)),
            Format::Plain => self.sink(|out| {
                let rows = items.iter().map(|item| {
                    vec![
                        Cow::Borrowed(item.action.as_bytes()),
                        Cow::Borrowed(item.reason.unwrap_or_default().as_bytes()),
                        Cow::Owned(item.allocated_bytes.to_string().into_bytes()),
                        Cow::Owned(
                            item.frees_bytes
                                .map_or_else(Vec::new, |n| n.to_string().into_bytes()),
                        ),
                        Cow::Borrowed(item.outcome.unwrap_or_default().as_bytes()),
                        Cow::Borrowed(item.path_bytes.as_slice()),
                    ]
                });
                let fields = [
                    "action",
                    "reason",
                    "allocated_bytes",
                    "frees_bytes",
                    "outcome",
                    "path",
                ];
                format::plain(out, &fields, rows, self.null, self.header)
            }),
            Format::Table | Format::Treemap => self.sink(|out| {
                if table {
                    let cells: Vec<Vec<String>> = items
                        .iter()
                        .map(|item| {
                            let action = match (item.reason, item.outcome) {
                                (Some(reason), _) => {
                                    format!("refused: {}", reason.replace('_', " "))
                                }
                                (None, Some(outcome)) => outcome.to_owned(),
                                (None, None) => item.action.to_owned(),
                            };
                            vec![
                                action,
                                self.units.size(item.allocated_bytes),
                                item.frees_bytes
                                    .map_or_else(|| "-".to_owned(), |n| self.units.size(n)),
                                printable(&item.path).into_owned(),
                            ]
                        })
                        .collect();
                    let columns = ["action", "size", "frees", "path"];
                    write!(out, "{}", table::grid(&columns, &cells, self.color))?;
                }
                // The message names the item, or a path under it, again.
                for item in items {
                    if let Some(error) = &item.error {
                        writeln!(
                            out,
                            "failed: {}: {}",
                            printable(&item.path),
                            printable(&error.message)
                        )?;
                    }
                }
                under(out, "", footer)
            }),
        };
        self.footer(footer);
        if !self.is_json() && !self.quiet {
            warn(&envelope.warnings);
        }
        written
    }

    /// Writes `query`'s answer: the envelope under `--json` (spilled past
    /// `--max-chars` like a list's) and as the one line of `--format
    /// ndjson`, tab-separated values under `--plain` (the columns' names
    /// first with `--header`, as every list's), a table under the table
    /// format. `footer` is the one line for people, after the table or on
    /// stderr in the machine formats.
    pub fn sql(
        &self,
        envelope: &ObjectEnvelope<SqlResult, SqlQueryBlock>,
        footer: &str,
    ) -> Result<(), Failure> {
        let result = &envelope.result;
        let written = match self.format {
            Format::Json => self.json(
                envelope.ok,
                envelope,
                &result.rows,
                &envelope.warnings,
                envelope.scan.as_ref().and_then(|scan| scan.id.as_deref()),
                "query",
            ),
            // One line, never spilled, as no `ndjson` answer is.
            Format::Ndjson => self.sink(|out| format::ndjson_answer(out, envelope)),
            Format::Plain => self.sink(|out| {
                let columns: Vec<&str> = result.columns.iter().map(String::as_str).collect();
                let records = result.rows.iter().map(|row| {
                    row.iter()
                        .map(|value| match value {
                            SqlValue::Null => Cow::Borrowed(&b""[..]),
                            SqlValue::Integer(n) => Cow::Owned(n.to_string().into_bytes()),
                            SqlValue::Real(x) => Cow::Owned(real(*x).into_bytes()),
                            SqlValue::Text(text) => Cow::Borrowed(text.as_bytes()),
                            SqlValue::Bytes(bytes) => Cow::Borrowed(bytes.as_slice()),
                        })
                        .collect()
                });
                format::plain(out, &columns, records, self.null, self.header)
            }),
            Format::Table | Format::Treemap => {
                let columns: Vec<String> = result
                    .columns
                    .iter()
                    .map(|c| printable(c).into_owned())
                    .collect();
                let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
                let cells: Vec<Vec<String>> = result
                    .rows
                    .iter()
                    .map(|row| {
                        row.iter()
                            .map(|value| match value {
                                SqlValue::Null => String::new(),
                                SqlValue::Integer(n) => n.to_string(),
                                SqlValue::Real(x) => real(*x),
                                SqlValue::Text(text) => printable(text).into_owned(),
                                SqlValue::Bytes(bytes) => {
                                    printable(&String::from_utf8_lossy(bytes)).into_owned()
                                }
                            })
                            .collect()
                    })
                    .collect();
                let grid = table::grid(&columns, &cells, self.color);
                self.sink(|out| under(out, &grid, footer))
            }
        };
        self.footer(footer);
        if !self.is_json() && !self.quiet {
            warn(&envelope.warnings);
        }
        written
    }

    /// Writes `records` as `--plain` does (tab-separated, `-0` and
    /// `--header` honoured), for a verb whose rows are not a list's.
    pub fn records<'a>(
        &self,
        fields: &[&str],
        records: impl Iterator<Item = Vec<Cow<'a, [u8]>>>,
    ) -> Result<(), Failure> {
        self.sink(|out| format::plain(out, fields, records, self.null, self.header))
    }

    /// Writes a listing of saved scans (`scans`) in the decided format,
    /// as [`Output::list`] writes a list verb's.
    pub fn listing<T: Row>(&self, listing: &Listing<T>, footer: &str) -> Result<(), Failure> {
        let chosen = self.chosen::<T>(listing.query.command)?;
        let written = match (self.format, &chosen) {
            (Format::Json, Some(chosen)) => {
                let selected = fields::select_listing(listing, chosen);
                self.json(
                    listing.ok,
                    &selected,
                    &selected.entries,
                    &listing.warnings,
                    None,
                    listing.query.command,
                )
            }
            (Format::Json, None) => self.json(
                listing.ok,
                listing,
                &listing.entries,
                &listing.warnings,
                None,
                listing.query.command,
            ),
            (Format::Ndjson, Some(chosen)) => self
                .sink(|out| format::ndjson_listing(out, &fields::select_listing(listing, chosen))),
            (Format::Ndjson, None) => self.sink(|out| format::ndjson_listing(out, listing)),
            (Format::Plain, chosen) => {
                self.sink(|out| self.plain(out, &listing.entries, chosen.as_deref()))
            }
            (Format::Table | Format::Treemap, _) => {
                let table = table::table(&listing.entries, self.units, "allocated", self.color);
                self.sink(|out| under(out, &table, footer))
            }
        };
        self.footer(footer);
        if !self.is_json() && !self.quiet {
            warn(&listing.warnings);
        }
        written
    }

    /// Writes a list verb's result in the decided format. `footer` is the
    /// one line for people: after the table, or on stderr in the machine
    /// formats. Warnings go in the envelope under JSON, on stderr otherwise.
    pub fn list<T: Row>(&self, envelope: &Envelope<T>, footer: &str) -> Result<(), Failure> {
        self.list_with(envelope, None, footer)
    }

    /// [`Output::list`] of `diff`, whose JSON envelope carries its totals
    /// as `diff` after the shared fields.
    pub fn list_diff<T: Row>(
        &self,
        envelope: &Envelope<T>,
        totals: &DiffTotals,
        footer: &str,
    ) -> Result<(), Failure> {
        self.list_with(envelope, Some(totals), footer)
    }

    fn list_with<T: Row>(
        &self,
        envelope: &Envelope<T>,
        totals: Option<&DiffTotals>,
        footer: &str,
    ) -> Result<(), Failure> {
        let verb = envelope.query.command;
        let chosen = self.chosen::<T>(verb)?;
        if let Some(chosen) = &chosen {
            let named = matches!(self.fields, Some(Fields::Named(_)));
            fields::check_attrs(chosen, envelope.scan.attrs, named)?;
        }
        let scan = envelope.scan.id.as_deref();
        let written = match (self.format, &chosen) {
            (Format::Json, Some(chosen)) => {
                let selected = fields::select(envelope, chosen);
                match totals {
                    Some(diff) => self.json(
                        envelope.ok,
                        &DiffEnvelope {
                            envelope: &selected,
                            diff,
                        },
                        &selected.entries,
                        &envelope.warnings,
                        scan,
                        verb,
                    ),
                    None => self.json(
                        envelope.ok,
                        &selected,
                        &selected.entries,
                        &envelope.warnings,
                        scan,
                        verb,
                    ),
                }
            }
            (Format::Json, None) => match totals {
                Some(diff) => self.json(
                    envelope.ok,
                    &DiffEnvelope { envelope, diff },
                    &envelope.entries,
                    &envelope.warnings,
                    scan,
                    verb,
                ),
                None => self.json(
                    envelope.ok,
                    envelope,
                    &envelope.entries,
                    &envelope.warnings,
                    scan,
                    verb,
                ),
            },
            (Format::Ndjson, Some(chosen)) => {
                self.sink(|out| format::ndjson(out, &fields::select(envelope, chosen), totals))
            }
            (Format::Ndjson, None) => self.sink(|out| format::ndjson(out, envelope, totals)),
            (Format::Plain, chosen) => {
                self.sink(|out| self.plain(out, &envelope.entries, chosen.as_deref()))
            }
            (Format::Table | Format::Treemap, _) => {
                let size_kind = envelope.scan.size_kind;
                let table = table::table(&envelope.entries, self.units, size_kind, self.color);
                self.sink(|out| under(out, &table, footer))
            }
        };
        self.footer(footer);
        if !self.is_json() && !self.quiet {
            warn(&envelope.warnings);
        }
        written
    }

    /// Writes a list verb's rows as they are built, holding none of them,
    /// in a format that [`Output::streams`], which the caller has checked:
    /// `ndjson` (the header, a line per row, the trailer) or `--plain`,
    /// each row cut to `--fields` alone. `envelope` gives the header and
    /// the trailer; its entries are not read. `settle` answers for the rows
    /// once the last is written (a saved scan's read that failed while they
    /// were built, which the caller ends `rows` at, before the first row
    /// built from it): its failure ends the output there, without
    /// `ndjson`'s trailer, and is returned. The other formats hold every
    /// row ([`Output::list`]).
    pub fn list_rows<T: Row>(
        &self,
        envelope: &Envelope<T>,
        rows: impl Iterator<Item = T>,
        settle: impl FnOnce() -> Result<(), Failure>,
        footer: &str,
    ) -> Result<(), Failure> {
        self.rows_with(envelope, rows, None, settle, footer)
    }

    /// [`Output::list_rows`] of `diff`, whose `ndjson` names the two scans
    /// in its first line and carries its totals in its last.
    pub fn list_rows_diff<T: Row>(
        &self,
        envelope: &Envelope<T>,
        rows: impl Iterator<Item = T>,
        totals: &DiffTotals,
        settle: impl FnOnce() -> Result<(), Failure>,
        footer: &str,
    ) -> Result<(), Failure> {
        self.rows_with(envelope, rows, Some(totals), settle, footer)
    }

    fn rows_with<T: Row>(
        &self,
        envelope: &Envelope<T>,
        rows: impl Iterator<Item = T>,
        totals: Option<&DiffTotals>,
        settle: impl FnOnce() -> Result<(), Failure>,
        footer: &str,
    ) -> Result<(), Failure> {
        debug_assert!(self.streams(), "list_rows in a format that holds its rows");
        let chosen = self.chosen::<T>(envelope.query.command)?;
        if let Some(chosen) = &chosen {
            let named = matches!(self.fields, Some(Fields::Named(_)));
            fields::check_attrs(chosen, envelope.scan.attrs, named)?;
        }
        // A failed settle stops the writer with an error of its own, and
        // the failure is returned in place of the write's.
        let mut failed = None;
        let settled = || {
            settle().map_err(|failure| {
                failed = Some(failure);
                std::io::Error::other("the rows could not be read")
            })
        };
        let written = match (self.format, chosen.as_deref()) {
            (Format::Ndjson, Some(chosen)) => self.sink(|out| {
                let rows = rows.map(|row| fields::selected(&row, chosen));
                format::ndjson_rows(out, envelope, rows, totals, settled)
            }),
            (Format::Ndjson, None) => {
                self.sink(|out| format::ndjson_rows(out, envelope, rows, totals, settled))
            }
            (_, chosen) => self.sink(|out| {
                self.plain_rows(out, rows, chosen)?;
                settled()
            }),
        };
        if let Some(failure) = failed {
            return Err(failure);
        }
        self.footer(footer);
        if !self.is_json() && !self.quiet {
            warn(&envelope.warnings);
        }
        written
    }

    /// `--fields help`, written: the fields of rows of type `T`, one per
    /// line (an object under JSON), and `true`; or `unknown_field` for a
    /// name `--fields` gives that `T` does not have, before anything runs.
    pub fn fields_first<T: Row>(&self, verb: &str) -> Result<bool, Failure> {
        match &self.fields {
            Some(Fields::Help) => {
                if self.is_json() {
                    #[derive(Serialize)]
                    struct Listed<'a> {
                        ok: bool,
                        schema_version: &'static str,
                        command: &'a str,
                        fields: &'static [&'static str],
                    }
                    let listed = Listed {
                        ok: true,
                        schema_version: duscope_core::envelope::SCHEMA_VERSION,
                        command: verb,
                        fields: T::NAMES,
                    };
                    self.answer(&listed)?;
                } else {
                    self.sink(|out| {
                        for name in T::NAMES {
                            writeln!(out, "{name}")?;
                        }
                        Ok(())
                    })?;
                }
                Ok(true)
            }
            Some(fields) => fields::chosen::<T>(fields, verb).map(|_| false),
            None => Ok(false),
        }
    }

    /// The fields `--fields` or `--detail` choose for rows of type `T`.
    fn chosen<T: Row>(&self, verb: &str) -> Result<Option<Vec<&'static str>>, Failure> {
        match &self.fields {
            Some(fields) => fields::chosen::<T>(fields, verb),
            None => Ok(None),
        }
    }

    /// `--plain` records of `rows`: their own fields, or `chosen`.
    fn plain<T: Row>(
        &self,
        out: &mut dyn Write,
        rows: &[T],
        chosen: Option<&[&'static str]>,
    ) -> std::io::Result<()> {
        match chosen {
            Some(chosen) => {
                let records = rows.iter().map(|row| fields::plain(row, chosen));
                format::plain(out, chosen, records, self.null, self.header)
            }
            None => format::plain(
                out,
                T::FIELDS,
                rows.iter().map(Row::plain),
                self.null,
                self.header,
            ),
        }
    }

    /// [`Output::plain`] of rows that are built as they are written.
    fn plain_rows<T: Row>(
        &self,
        out: &mut dyn Write,
        rows: impl Iterator<Item = T>,
        chosen: Option<&[&'static str]>,
    ) -> std::io::Result<()> {
        if self.header {
            format::heading(out, chosen.unwrap_or(T::FIELDS), self.null)?;
        }
        for row in rows {
            let record = match chosen {
                Some(chosen) => fields::plain(&row, chosen),
                None => row.plain(),
            };
            format::record(out, &record, self.null)?;
        }
        Ok(())
    }

    /// Writes `value`, an envelope of `rows` with `warnings` whose `ok` is
    /// `ok`, as JSON: whole, or past `--max-chars` (without `-o`) to a file
    /// as it is written, and on stdout the stub that names it with the first
    /// rows. `scan` and `verb` name the file.
    fn json<V: Serialize, T: Serialize>(
        &self,
        ok: bool,
        value: &V,
        rows: &[T],
        warnings: &[Warning],
        scan: Option<&str>,
        verb: &str,
    ) -> Result<(), Failure> {
        self.spillable(ok, rows, warnings, scan, verb, |out| {
            json::to_writer(out, value).map_err(std::io::Error::from)
        })
    }

    /// Writes the JSON envelope `write` writes, without its newline, of
    /// `rows` with `warnings`: to the `-o` file or stdout whole, never held,
    /// where nothing spills (`-o`, `--max-chars 0`, or an envelope that is
    /// not `ok`, whose error and outcome the stub would not hold); else
    /// whole while it fits the budget ([`spill::Budget`]), held as it is
    /// written, and past it to a spill file from that write on
    /// ([`spill::stream`]), with the stub on stdout in its place. `scan` and
    /// `verb` name the file. A failed envelope a verb an MCP tool runs
    /// writes, the server cuts to fit (`duscope_mcp::tools`).
    fn spillable<T: Serialize>(
        &self,
        ok: bool,
        rows: &[T],
        warnings: &[Warning],
        scan: Option<&str>,
        verb: &str,
        write: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
    ) -> Result<(), Failure> {
        let spill_dir = self
            .spill_dir
            .as_deref()
            .filter(|_| ok && self.file.is_none() && self.max_chars > 0);
        let Some(dir) = spill_dir else {
            return self.sink(|out| {
                write(out)?;
                out.write_all(b"\n")
            });
        };
        let budget = spill::Budget::new(self.max_chars, self.capture.is_some());
        match spill::stream(dir, scan, verb, budget, write)? {
            spill::Streamed::Whole(text) => self.sink(|out| out.write_all(&text)),
            spill::Streamed::Spilled { path, chars, bytes } => {
                let stub = spill::stub(rows, warnings, &path, bytes, chars, budget);
                self.sink(|out| format::json(out, &stub))
            }
        }
    }

    /// Writes `text`, a JSON document that is not an envelope (`schema
    /// --envelope`'s schema), with its newline: as it is from a shell; for a
    /// verb an MCP tool runs, past the budget to a spill file named after
    /// `verb`, as an envelope is ([`Output::spillable`]).
    pub fn json_text(&self, text: &str, verb: &str) -> Result<(), Failure> {
        if self.capture.is_none() {
            return self.bytes(text.as_bytes());
        }
        let text = text.trim_end_matches('\n');
        self.spillable::<()>(true, &[], &[], None, verb, |out| {
            out.write_all(text.as_bytes())
        })
    }

    /// Writes to the `-o` file, whole or not at all and never through a
    /// planted link at its name ([`file::write`]), or to stdout; a closed
    /// pipe on stdout ends the output quietly.
    pub fn sink(
        &self,
        write: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
    ) -> Result<(), Failure> {
        match &self.file {
            Some(path) => file::write(path, write),
            None => self.stdout(write),
        }
    }

    /// Whether what this command writes reaches a terminal: stdout, or the
    /// `-o` file where it is one (`/dev/tty`; `/dev/stdout` or `/dev/fd/1`
    /// when stdout is one). A verb an MCP tool runs writes to the server,
    /// never a terminal.
    ///
    /// The `-o` file is one where its name leads to a character device that,
    /// opened to be written as [`file::write`] opens it (without waiting, and
    /// never taken as the controlling terminal), is a terminal: `/dev/null`
    /// is not. Nothing else is opened, so a FIFO's reader never sees a writer
    /// come and go.
    pub fn to_terminal(&self) -> bool {
        if self.capture.is_some() {
            return false;
        }
        match &self.file {
            Some(path) => {
                std::fs::metadata(path).is_ok_and(|m| m.file_type().is_char_device())
                    && duscope_walk::open_to_write_no_wait(path).is_ok_and(|f| f.is_terminal())
            }
            None => std::io::stdout().is_terminal(),
        }
    }

    /// Writes `bytes` as they are (the treemap's escapes and cells) to the
    /// `-o` file or stdout.
    pub fn bytes(&self, bytes: &[u8]) -> Result<(), Failure> {
        self.sink(|out| out.write_all(bytes))
    }

    /// Reports a failure: the error envelope on stdout under JSON (under
    /// `--format ndjson` as a line, `type` `error`), two lines on stderr
    /// otherwise.
    pub fn failure(&self, failure: &Failure) {
        self.report(
            failure,
            |envelope| {
                self.stdout(|out| match self.format {
                    Format::Ndjson => format::ndjson_error(out, envelope),
                    _ => format::json(out, envelope),
                })
            },
            to_stderr,
        );
    }

    /// Writes `value`, a one-object answer whose type is no envelope's
    /// (`--fields help`'s, `agent --skill`'s): JSON under `--json`, the
    /// one line of `--format ndjson` (`type` `result`) under that.
    pub fn answer(&self, value: &impl Serialize) -> Result<(), Failure> {
        self.sink(|out| match self.format {
            Format::Ndjson => format::ndjson_answer(out, value),
            _ => format::json(out, value),
        })
    }

    /// The one line for people, on stderr in the machine formats. A verb
    /// run for an MCP tool writes none: its stderr is the server's log.
    fn footer(&self, footer: &str) {
        if self.is_machine() && self.capture.is_none() {
            stderr_line(footer);
        }
    }

    /// Writes to stdout, or to the capture of a verb an MCP tool runs.
    fn stdout(
        &self,
        write: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
    ) -> Result<(), Failure> {
        let Some(capture) = &self.capture else {
            return emit(write);
        };
        write(&mut *capture.borrow_mut()).map_err(|e| {
            Failure::new(
                Exit::Runtime,
                "io_error",
                format!("cannot write the output: {e}"),
            )
            .hint(crate::verbs::write_hint(crate::verbs::WriteTo::Writable))
        })
    }

    /// Reports `failure` through `write` (the envelope to stdout) or
    /// `fallback` (stderr). An envelope that cannot be written (a full
    /// disk, a quota: the stdout that just failed) falls back to stderr, so
    /// the message is not lost; a closed pipe stays quiet, and the exit code
    /// reports the failure either way.
    fn report(
        &self,
        failure: &Failure,
        write: impl FnOnce(&ErrorEnvelope) -> Result<(), Failure>,
        fallback: impl FnOnce(&Failure),
    ) {
        if self.is_json() && write(&format::error_envelope(failure)).is_ok() {
            return;
        }
        fallback(failure);
    }
}

/// Writes `table`, then `footer`, the one line for people under it, its
/// control characters shown as escapes (`\x1b`) as the table's rows show
/// them: a footer may name a path (the directory that changed first, the
/// file imported, the index directory).
fn under(out: &mut dyn Write, table: &str, footer: &str) -> std::io::Result<()> {
    writeln!(out, "{table}{}", printable(footer))
}

/// The error envelope of `failure` as `--json` writes it, without the
/// newline.
pub fn error_json(failure: &Failure) -> String {
    json::to_string(&format::error_envelope(failure)).unwrap_or_default()
}

/// Warnings for people, on stderr.
pub fn warn(warnings: &[Warning]) {
    for warning in warnings {
        stderr_line(&format!("warning: {}", warning.message));
        if let Some(hint) = &warning.hint {
            stderr_line(&format!("hint: {hint}"));
        }
    }
}

/// Writes one line to stderr, its control characters shown as escapes
/// (`\x1b`) as the tables show them, since a message repeats file names and
/// arguments, which must not drive the terminal. Unlike `eprintln!`, it does
/// not panic when stderr is a closed pipe (`duscope … 2>&1 | head`): the
/// line is dropped.
pub fn stderr_line(line: &str) {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{}", printable(line));
}

/// The conventions' error object of `failure`, as the error envelope holds
/// it: for a verb that writes its failure in its own answer.
pub fn error_object(failure: &Failure) -> duscope_core::envelope::ErrorObject {
    format::error_envelope(failure).error
}

/// Whether a person can answer a question: stdin and stderr are both
/// terminals.
pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// How long a terminal must have given no line before a question is asked on
/// it. A paste longer than the terminal holds (some 1 KB on macOS, 4 KB and
/// more on Linux) waits in the program that draws the terminal, which writes
/// on as what it wrote is read or discarded: this is longer than one takes to,
/// so that none of it is left to answer the question.
const QUIET: Duration = Duration::from_millis(250);

/// How long a terminal may go on giving lines before the question is given
/// up.
const QUIET_BY: Duration = Duration::from_secs(1);

/// How long between two discards while the terminal is waited on, at most: a
/// paste with no end of line in it is seen only as room made for more of it.
const DISCARD_EVERY: Duration = Duration::from_millis(5);

/// How long after an answer a line still came with it: a paste's next one,
/// not a person's.
const BEHIND: Duration = Duration::from_millis(100);

/// Discards what the terminal open on `fd` received, and what it goes on to
/// receive until it has given no line for [`QUIET`]: whether it came to that
/// within [`QUIET_BY`].
fn quieted(fd: BorrowedFd<'_>) -> std::io::Result<bool> {
    let start = Instant::now();
    let mut last_line = start;
    loop {
        if duscope_walk::terminal_line_within(fd, DISCARD_EVERY)? {
            last_line = Instant::now();
        }
        duscope_walk::discard_terminal_input(fd)?;
        if last_line.elapsed() >= QUIET {
            return Ok(true);
        }
        if start.elapsed() >= QUIET_BY {
            return Ok(false);
        }
    }
}

/// Asks `question` on stderr and reads the answer, one line of stdin;
/// `None` at the end of the input or when it cannot be read. On a terminal
/// what was typed or pasted before the question is discarded first, until the
/// terminal is quiet ([`quieted`]): it answers something else. Where it
/// cannot be, or the terminal goes on giving lines, nothing is asked, since
/// what comes could be taken for an answer; and an answer with another line
/// right behind it ([`BEHIND`]) is none, but part of a paste.
pub fn ask(question: &str) -> Option<String> {
    let stdin = std::io::stdin();
    let terminal = stdin.is_terminal();
    if terminal {
        match quieted(stdin.as_fd()) {
            Ok(true) => {}
            Ok(false) => {
                log::warn!("the terminal goes on receiving input: the question is not asked");
                return None;
            }
            Err(e) => {
                log::warn!(
                    "what was typed before the question cannot be discarded ({e}): not asked"
                );
                return None;
            }
        }
    }
    {
        let mut err = std::io::stderr().lock();
        let _ = write!(err, "{question}");
        let _ = err.flush();
    }
    let mut line = String::new();
    match stdin.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        // Where that cannot be told, it is taken for one.
        Ok(_)
            if terminal
                && duscope_walk::terminal_line_within(stdin.as_fd(), BEHIND).unwrap_or(true) =>
        {
            log::warn!("more input came right behind the answer: it is taken for a paste");
            None
        }
        Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_owned()),
    }
}

/// A failure for people, on stderr.
pub fn to_stderr(failure: &Failure) {
    stderr_line(&format!("duscope: {}", failure.message));
    if let Some(hint) = &failure.hint {
        stderr_line(&format!("hint: {hint}"));
    }
}

#[cfg(test)]
mod tests {
    use duscope_core::envelope::{
        ByTypeEntry, CacheEntry, CheckedEntry, DiffEntry, Fields as _, ProjectEntry, PrunedEntry,
        SavedScanEntry, ScanErrorEntry, StaleEntry, TopEntry, TreeEntry,
    };
    use duscope_core::interchange::flat;

    use super::format::EnvVars;
    use super::{Format, FormatArg, Output, OutputArgs};
    use crate::cli::TreemapWhen;
    use crate::verbs::{Exit, Failure};

    #[test]
    fn p5_cli_08_no_row_has_a_field_named_type() {
        // An ndjson line's `type` is the line's: a row's field of that name
        // would be written beside it.
        let rows: [(&str, &[&str]); 12] = [
            ("top", TopEntry::NAMES),
            ("tree", TreeEntry::NAMES),
            ("by-type", ByTypeEntry::NAMES),
            ("stale", StaleEntry::NAMES),
            ("caches", CacheEntry::NAMES),
            ("caches --by-project", ProjectEntry::NAMES),
            ("diff", DiffEntry::NAMES),
            ("scans", SavedScanEntry::NAMES),
            ("scans --prune", PrunedEntry::NAMES),
            ("scans --check", CheckedEntry::NAMES),
            ("explain --errors", ScanErrorEntry::NAMES),
            ("export", &flat::FIELDS),
        ];
        for (verb, names) in rows {
            assert!(!names.contains(&"type"), "{verb}: {names:?}");
        }
    }

    #[test]
    fn p1_cli_02_scan_draws_a_treemap_on_a_terminal_and_the_flags_win() {
        let env = EnvVars::default();
        let decide = |args: &OutputArgs, treemap| {
            Output::decide_with(args, treemap, &env, true)
                .unwrap()
                .format
        };
        let none = OutputArgs::default();
        assert_eq!(decide(&none, Some(TreemapWhen::Auto)), Format::Treemap);
        assert_eq!(decide(&none, Some(TreemapWhen::Never)), Format::Table);
        assert_eq!(decide(&none, None), Format::Table);
        let json = OutputArgs {
            json: true,
            ..OutputArgs::default()
        };
        assert_eq!(decide(&json, Some(TreemapWhen::Always)), Format::Json);
        // --treemap always draws one when stdout is not a terminal.
        let piped = Output::decide_with(&none, Some(TreemapWhen::Always), &env, false).unwrap();
        assert_eq!(piped.format, Format::Treemap);
        let piped = Output::decide_with(&none, Some(TreemapWhen::Auto), &env, false).unwrap();
        assert_eq!(piped.format, Format::Plain);
    }

    #[test]
    fn p1_cli_02_a_list_verb_asked_for_a_treemap_shows_its_table() {
        let treemap = OutputArgs {
            format: Some(FormatArg::Treemap),
            ..OutputArgs::default()
        };
        for tty in [true, false] {
            let decided = Output::decide_with(&treemap, None, &EnvVars::default(), tty).unwrap();
            assert_eq!(decided.format, Format::Table);
        }
        let env = EnvVars {
            duscope_format: Some("treemap".to_owned()),
            ..EnvVars::default()
        };
        let none = OutputArgs::default();
        assert_eq!(
            Output::decide_with(&none, None, &env, false)
                .unwrap()
                .format,
            Format::Table
        );
        // scan still draws it.
        assert_eq!(
            Output::decide_with(
                &treemap,
                Some(TreemapWhen::Auto),
                &EnvVars::default(),
                false
            )
            .unwrap()
            .format,
            Format::Treemap
        );
    }

    #[test]
    fn p5_cli_07b_a_failed_write_of_a_captured_output_says_what_to_run() {
        let mut output =
            Output::decide_with(&OutputArgs::default(), None, &EnvVars::default(), false).unwrap();
        output.capture = Some(std::rc::Rc::default());
        let failure = output
            .stdout(|_| Err(std::io::Error::from_raw_os_error(28)))
            .unwrap_err();
        assert_eq!(failure.code, "io_error");
        assert!(
            failure.message.starts_with("cannot write the output: "),
            "{}",
            failure.message
        );
        let hint = failure.hint.unwrap();
        assert!(hint.contains(" again with -o FILE, "), "{hint}");
        crate::verbs::answering_from("3f9a00c1", std::path::Path::new("/data/tree"));
        let hint = output
            .stdout(|_| Err(std::io::Error::from_raw_os_error(28)))
            .unwrap_err()
            .hint
            .unwrap();
        assert!(
            hint.contains(" /data/tree --scan 3f9a00c1 -o FILE, "),
            "{hint}"
        );
    }

    #[test]
    fn p1_cli_02_a_failure_stdout_cannot_take_reaches_stderr() {
        let json = Output::decide_with(
            &OutputArgs {
                json: true,
                ..OutputArgs::default()
            },
            None,
            &EnvVars::default(),
            false,
        )
        .unwrap();
        let table =
            Output::decide_with(&OutputArgs::default(), None, &EnvVars::default(), true).unwrap();
        let failure = Failure::new(Exit::Runtime, "io_error", "cannot write the output: full");
        let full = || {
            Err(Failure::new(
                Exit::Runtime,
                "io_error",
                "cannot write the output: No space left on device",
            ))
        };
        // Under JSON the envelope goes to stdout; when that fails, the
        // failure goes to stderr instead of nowhere.
        let reported = |output: &Output, write_ok: bool| {
            let mut written = None;
            let mut fallen_back = None;
            output.report(
                &failure,
                |envelope| {
                    written = Some(envelope.error.code);
                    if write_ok { Ok(()) } else { full() }
                },
                |f| fallen_back = Some(f.message.clone()),
            );
            (written, fallen_back)
        };
        assert_eq!(reported(&json, true), (Some("io_error"), None));
        assert_eq!(
            reported(&json, false),
            (Some("io_error"), Some(failure.message.clone()))
        );
        // The human formats write to stderr only.
        assert_eq!(
            reported(&table, true),
            (None, Some(failure.message.clone()))
        );
    }

    #[test]
    fn p5_sec_15_the_line_under_a_table_shows_its_control_characters_escaped() {
        // A table whose heading is bold, as `--color always` draws it.
        let table = super::table::grid(&["size", "path"], &[vec!["1".into(), "a".into()]], true);
        assert!(table.starts_with("\x1b[1m"), "{table:?}");
        // ESC, an operating system command ended by BEL, and U+009B (CSI).
        let footer = "first changed: /t/evil-\x1b[31mRED\x1b]0;PWNED\x07-\u{9b}2J-end";
        let mut out = Vec::new();
        super::under(&mut out, &table, footer).unwrap();
        // The table keeps its own escape; the footer's show as `\xNN`.
        let shown = "first changed: /t/evil-\\x1b[31mRED\\x1b]0;PWNED\\x07-\\x9b2J-end";
        assert_eq!(String::from_utf8(out).unwrap(), format!("{table}{shown}\n"));
    }
}
