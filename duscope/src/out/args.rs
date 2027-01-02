//! The output flags, which every verb takes before or after its name.

// Help text is plain text, and a flag struct is a set of switches.
#![allow(clippy::doc_markdown, clippy::struct_excessive_bools)]

use std::path::PathBuf;

use clap::{Args, ValueEnum};

/// How a command writes its result.
#[derive(Debug, Clone, Default, Args)]
#[command(next_help_heading = "Output")]
pub struct OutputArgs {
    /// Print the JSON envelope (--format json)
    // Beside --format only for import, whose input --format names: main
    // refuses the pair for the other verbs.
    #[arg(long, global = true, conflicts_with = "plain")]
    pub json: bool,

    /// One tab-separated record per line, sizes in bytes (--format plain)
    ///
    /// Each field is escaped as names are shown: a backslash as \\, a control character as \x and
    /// its two hex digits (a tab as \x09), so no field holds a tab, a newline or NUL; --json gives
    /// the exact bytes. No trailer: rows cut short by a failed read (exit 5) end with no mark
    #[arg(long, global = true)]
    pub plain: bool,

    /// The output format
    ///
    /// ndjson ends with an end line, which a failed read (exit 5) leaves out
    #[arg(long, global = true, value_enum, value_name = "FORMAT")]
    pub format: Option<FormatArg>,

    /// When to use colour
    #[arg(long, global = true, value_enum, value_name = "WHEN")]
    pub color: Option<ColorWhen>,

    /// Never use colour (--color never)
    #[arg(long, global = true, conflicts_with = "color")]
    pub no_color: bool,

    /// Show sizes in powers of 1,000 (kB, MB, GB)
    #[arg(long, global = true)]
    pub si: bool,

    /// Show sizes as exact byte counts
    #[arg(short = 'b', long, global = true, conflicts_with = "si")]
    pub bytes: bool,

    /// End each --plain record with NUL instead of a newline
    ///
    /// The fields are escaped as names are shown, as under --plain (a backslash as \\, a tab as
    /// \x09), so a name that holds either reaches xargs -0 as another name; --json gives the exact
    /// bytes
    #[arg(short = '0', long, global = true)]
    pub null: bool,

    /// Start --plain output with a line of field names
    #[arg(long, global = true)]
    pub header: bool,

    /// The fields of each row, comma-separated, in that order (help lists them)
    ///
    /// For a verb that lists rows, under --json, ndjson and --plain (tables keep their columns);
    /// the verbs that answer one object or text refuse it
    #[arg(long, global = true, value_name = "FIELDS", conflicts_with = "detail")]
    pub fields: Option<String>,

    /// Every field of each row
    ///
    /// As --fields: for a verb that lists rows, under --json, ndjson and --plain
    #[arg(long, global = true)]
    pub detail: bool,

    /// Write the output to FILE, with no --limit cap and no --max-chars
    #[arg(short = 'o', long = "output", global = true, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Put a JSON envelope over N characters in a file; print its first rows
    ///
    /// The file goes in the index directory's out/, and stays there until scans --prune,
    /// which removes those over a week old
    ///
    /// Default 24000; 0 never
    #[arg(long, global = true, value_name = "N")]
    pub max_chars: Option<usize>,

    /// The configuration file's `format`, which decides only when no flag,
    /// `DUSCOPE_FORMAT`, agent variable or `CI` does.
    #[arg(skip)]
    pub configured: Option<FormatArg>,

    /// `-q`: warnings stay off stderr.
    #[arg(skip)]
    pub quiet: bool,
}

/// `--format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FormatArg {
    /// The treemap (scan), on a terminal
    Treemap,
    /// Tables for people
    Table,
    /// Tab-separated records
    Plain,
    /// The JSON envelope
    Json,
    /// One JSON object per line, every row unless --limit
    Ndjson,
    /// ncdu's JSON (export, import)
    Ncdu,
    /// GrandPerspective's .gpscan (export, import)
    Gpscan,
    /// QDirStat's cache file (export)
    Qdirstat,
    /// Comma-separated values, a row an entry (export)
    Csv,
    /// gdu's JSON (import)
    Gdu,
    /// An SVG picture of the treemap (render)
    Svg,
    /// A PNG picture of the treemap (render)
    Png,
}

impl FormatArg {
    /// The verb a format belongs to, for a format only one verb takes;
    /// `None` for the output formats every verb takes.
    #[must_use]
    pub fn verbs(self) -> Option<&'static str> {
        match self {
            FormatArg::Ncdu | FormatArg::Gpscan => Some("export and import"),
            FormatArg::Qdirstat | FormatArg::Csv => Some("export"),
            FormatArg::Gdu => Some("import"),
            FormatArg::Svg | FormatArg::Png => Some("render"),
            _ => None,
        }
    }
}

/// `--color`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorWhen {
    /// On a terminal, unless NO_COLOR or TERM=dumb
    Auto,
    /// Always
    Always,
    /// Never
    Never,
}
