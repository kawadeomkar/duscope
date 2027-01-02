//! The verbs, and the failures they report.

mod clean;
mod completions;
mod diff;
mod explain;
mod export;
mod import;
mod man;
pub mod mcp;
mod next;
mod query;
mod render;
mod rescan;
mod scan;
mod scans;
mod schema;
mod source;
mod sql;
mod summary;
mod treemap;
mod view;

pub use scan::report_interrupt;
pub(crate) use source::{Named, named_file_failure};

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use clap::CommandFactory;
use duscope_core::envelope::{
    ByTypeEntry, CacheEntry, CheckedEntry, DiffEntry, ErrorCode, Fields as RowFields, ProjectEntry,
    PrunedEntry, SCHEMA_VERSION, SavedScanEntry, ScanErrorEntry, StaleEntry, Tool, TopEntry,
    TreeEntry, Warning,
};
use serde::Serialize;

use crate::cli::{Cli, Verb, visible_verbs};
use crate::out::{Fields, FormatArg, Output, OutputArgs};

/// The exit codes of the conventions appendix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Success, partial reads included.
    Success = 0,
    /// A runtime error.
    Runtime = 1,
    /// A usage error.
    Usage = 2,
    /// The path (or scan) does not exist.
    NotFound = 3,
    /// Permission denied on a path or a file the command names, or partial
    /// reads under `--strict`.
    Permission = 4,
    /// A saved scan of another index version, or a damaged one.
    Index = 5,
    /// Interrupted (SIGINT).
    Interrupted = 130,
}

impl Exit {
    /// The process exit status.
    pub fn code(self) -> u8 {
        self as u8
    }

    /// The exit code the error code `code` carries
    /// (`duscope_core::envelope::ERROR_TABLE`): a runtime error for a string
    /// that is no error code.
    pub fn of(code: &str) -> Exit {
        match ErrorCode::of(code).map(|row| row.exit) {
            Some(2) => Exit::Usage,
            Some(3) => Exit::NotFound,
            Some(4) => Exit::Permission,
            Some(5) => Exit::Index,
            Some(130) => Exit::Interrupted,
            _ => Exit::Runtime,
        }
    }
}

/// Why a verb failed: an exit code, the error code of the conventions
/// appendix, one sentence for the user, and a hint naming a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The exit code.
    pub exit: Exit,
    /// The error code (`scan_not_found`, `permission_denied`, …).
    pub code: &'static str,
    /// One sentence.
    pub message: String,
    /// One imperative sentence naming a command, where one helps.
    pub hint: Option<String>,
    /// Whether the verb wrote its answer already: `clean`'s plan with its
    /// error, `scans --check`'s rows, or the output of a scan whose save
    /// failed after it. The failure then goes to stderr alone.
    pub reported: bool,
    /// Who can fix it, where its code alone does not say: `user` for a
    /// refusal a command could lift at a cost only the person may choose
    /// ([`Failure::for_the_user`]); `None`, and the code says.
    pub fixable_by: Option<&'static str>,
    /// Whether the same command may succeed if run again, where its code
    /// alone does not say ([`Failure::not_retryable`]); `None`, and the code
    /// says (`duscope_core::envelope::ERROR_TABLE`).
    pub retryable: Option<bool>,
    /// Whether it is an error in the configuration file or a file it names
    /// ([`Failure::of_configuration`]), which is reported as the flags and
    /// the environment ask, never as the file's own `format` does.
    pub configured: bool,
}

impl Failure {
    /// A failure with no hint.
    pub fn new(exit: Exit, code: &'static str, message: impl Into<String>) -> Failure {
        Failure {
            exit,
            code,
            message: message.into(),
            hint: None,
            reported: false,
            fixable_by: None,
            retryable: None,
            configured: false,
        }
    }

    /// The failure, of a value of the configuration file on `at`
    /// (`file:line`, [`duscope_core::config::Config::at`]): reported as the
    /// flags ask, its message naming where the value is. A tool call's
    /// reply names no place in the file, as it quotes none of it
    /// ([`mcp::unquoted`]).
    #[must_use]
    pub fn of_configuration(mut self, at: Option<&str>) -> Failure {
        self.configured = true;
        if let Some(at) = at
            && mcp::bound_roots().is_none()
        {
            self.message = format!("{} ({at})", self.message);
        }
        self
    }

    /// The failure with a hint.
    #[must_use]
    pub fn hint(mut self, hint: impl Into<String>) -> Failure {
        self.hint = Some(hint.into());
        self
    }

    /// The failure, for the person to settle (`fixable_by` `user`),
    /// whatever its code: a refusal its hint's command lifts, at a cost
    /// only they may choose.
    #[must_use]
    pub fn for_the_user(mut self) -> Failure {
        self.fixable_by = Some("user");
        self
    }

    /// The failure, for the calling agent to settle (`fixable_by` `agent`),
    /// whatever its code: its hint is a command the agent can run.
    #[must_use]
    pub fn for_the_agent(mut self) -> Failure {
        self.fixable_by = Some("agent");
        self
    }

    /// The failure, which the same command run again meets again
    /// (`retryable` false), whatever its code.
    #[must_use]
    pub fn not_retryable(mut self) -> Failure {
        self.retryable = Some(false);
        self
    }

    /// The failure, written already in the verb's answer.
    #[must_use]
    pub fn reported(mut self) -> Failure {
        self.reported = true;
        self
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

thread_local! {
    /// The verb that runs on this thread, as [`set_running_verb`] names it:
    /// what a hint given deep in a verb names.
    static VERB: std::cell::Cell<&'static str> = const { std::cell::Cell::new("scan") };
}

/// The verb that runs on this thread, as the command line names it
/// (`scan` for the form without one).
pub(crate) fn running_verb() -> &'static str {
    VERB.with(std::cell::Cell::get)
}

/// Names `verb` (`None`, the form without one: `scan`) as the verb that
/// runs on this thread ([`running_verb`]): before the configuration is
/// read, whose failure's hint names it too, and again by [`run`].
pub(crate) fn set_running_verb(verb: Option<&Verb>) {
    VERB.with(|running| running.set(verb.map_or("scan", verb_name)));
}

thread_local! {
    /// The configuration's `index_dir` as the command on this thread read
    /// it ([`set_configured_index_dir`]).
    static CONFIGURED_INDEX_DIR: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Records `dir`, the configuration's `index_dir` (`None` where it names
/// none), for the command on this thread, once the file is read: the
/// directory a command without `--index-dir` or `DUSCOPE_INDEX_DIR`
/// reads, so that a hint naming a scan saved there needs neither.
pub(crate) fn set_configured_index_dir(dir: Option<PathBuf>) {
    CONFIGURED_INDEX_DIR.with(|configured| configured.replace(dir));
}

/// The configuration's `index_dir` for the command on this thread
/// ([`set_configured_index_dir`]).
pub(crate) fn configured_index_dir() -> Option<PathBuf> {
    CONFIGURED_INDEX_DIR.with(|configured| configured.borrow().clone())
}

/// How a hint tells its reader to run the verb on this thread again: `run
/// duscope VERB` from a shell; under an MCP tool call, which takes no
/// command line, `call duscope_TOOL`.
pub(crate) fn run_again() -> String {
    let verb = running_verb();
    if mcp::running_call().is_some() {
        match verb {
            "clean" => "call duscope_delete".to_owned(),
            verb => format!("call duscope_{}", verb.replace('-', "_")),
        }
    } else {
        format!("run duscope {verb}")
    }
}

/// The hint of `attrs_not_collected` where a scan with `--attrs full` holds
/// what the command asks for and the command chose its scan itself: given
/// the flag, it passes over the saved scans without them, and scans where
/// none has them. A scan named outright takes another ([`source::attrs_of_named`]).
pub(crate) const WITH_FULL_ATTRS: &str = "Rerun the command with --attrs full";

/// The message of every refusal for want of an index directory
/// ([`no_index_dir`]). A `HOME` or `XDG_CACHE_HOME` that is relative names
/// none, as one that is unset or empty.
pub(crate) const NO_INDEX_DIR: &str =
    "no index directory: neither HOME nor XDG_CACHE_HOME names an absolute directory";

/// The index directory, resolved once for the command, before its verb
/// runs: `given` (`--index-dir`, which holds `DUSCOPE_INDEX_DIR`, then the
/// configuration's `index_dir`, when the flag is not given), else the
/// default under `env`'s `XDG_CACHE_HOME` or `HOME`
/// ([`duscope_core::index::default_dir`]). `None` when nothing names one:
/// a verb that needs one then refuses ([`needed`]), and one that saves
/// only as a bonus saves nothing.
pub fn index_dir(
    given: Option<PathBuf>,
    env: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    given.or_else(|| duscope_core::index::default_dir(env))
}

/// The refusal of `verb`, which needs an index directory and has none:
/// `usage`, before any walk, read or save. The hint is a fix to the
/// command, so `usage`'s defaults hold.
pub fn no_index_dir(verb: &str) -> Failure {
    Failure::new(Exit::Usage, "usage", NO_INDEX_DIR).hint(format!(
        "Run duscope {verb} with --index-dir naming the directory"
    ))
}

/// `index_dir`, for the verb on this thread, which needs one: to look a
/// saved scan up, to save one it was asked to save, or for the key of the
/// handles. [`no_index_dir`] where there is none.
pub(crate) fn needed(index_dir: Option<&Path>) -> Result<&Path, Failure> {
    index_dir.ok_or_else(|| no_index_dir(running_verb()))
}

/// The working directory, which a relative path needs, or a verb that
/// reads it where no path is given. One that cannot be read (removed, or a
/// directory above it no longer searchable) is `io_error`, which the same
/// command run from there meets again.
pub(crate) fn working_dir() -> Result<PathBuf, Failure> {
    std::env::current_dir().map_err(|e| {
        Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot read the working directory: {e}"),
        )
        .hint("cd to an existing directory, or give an absolute path")
        .not_retryable()
    })
}

/// The working directory ([`working_dir`]) where one of `paths`, each a
/// path the command joins to it, is relative; else the empty path, which
/// an absolute path joined to it stays: a command whose paths are all
/// absolute reads no working directory, so one that is gone stops none of
/// them. A verb that reads the working directory where no path is given
/// passes `.` for it.
pub(crate) fn working_dir_for<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
) -> Result<PathBuf, Failure> {
    if paths.into_iter().any(Path::is_relative) {
        working_dir()
    } else {
        Ok(PathBuf::new())
    }
}

thread_local! {
    /// The saved scan the verb on this thread answers from, and the path
    /// it answers at, as [`answering_from`] names them: what the hint of a
    /// failed write of its output names ([`write_hint`]).
    static ANSWERED_FROM: std::cell::RefCell<Option<(String, PathBuf)>> =
        const { std::cell::RefCell::new(None) };
}

/// Names the saved scan `id`, read at `path` (absolute), as the one the
/// verb on this thread answers from: a scan it saved before its output, or
/// one it read by an id, a prefix or `latest` (not by its file).
pub(crate) fn answering_from(id: &str, path: &Path) {
    ANSWERED_FROM.with(|from| *from.borrow_mut() = Some((id.to_owned(), path.to_owned())));
}

/// Where a failed write of the output is to go instead, for
/// [`write_hint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteTo {
    /// A file the command can write: stdout, or the `-o` file, failed as it
    /// was written.
    Writable,
    /// A regular file of the user's own: the `-o` file is refused for what
    /// it is (a device, a descriptor duscope was not started with, another
    /// user's file).
    Own,
}

/// The hint of an output that could not be written: from a shell, the verb
/// on this thread again with `-o FILE`, `to` saying what FILE is; after a
/// saved scan ([`answering_from`]), naming it with `--scan` and its path, so
/// that the output is written from it with no scan run again. A tool call,
/// whose output is its reply, is called again.
pub(crate) fn write_hint(to: WriteTo) -> String {
    let verb = running_verb();
    if let Some(call) = run_again().strip_prefix("call ") {
        return format!("Call {call} again");
    }
    let file = match to {
        WriteTo::Writable => "a file you can write",
        WriteTo::Own => "a regular file of your own",
    };
    ANSWERED_FROM.with(|from| match &*from.borrow() {
        Some((id, path)) => format!(
            "Run duscope {verb} {} --scan {id} -o FILE, with the command's other flags and FILE \
             {file}, to write the output from the saved scan",
            treemap::shell_quote(&path.to_string_lossy())
        ),
        None => format!("Run duscope {verb} again with -o FILE, FILE {file}"),
    })
}

/// Runs the verb `cli` names, writing as `output` says, with the index
/// directory `index_dir` resolved for the command ([`index_dir`]): no verb
/// resolves it again.
pub fn run(cli: Cli, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    set_running_verb(cli.verb.as_ref());
    ANSWERED_FROM.with(|from| from.borrow_mut().take());
    if let Some(does) = own_text(cli.verb.as_ref()) {
        refuse_output_flags(&cli.output, does)?;
    }
    if let Some(fields) = &output.fields {
        match (row_fields(&cli), fields) {
            (Some((verb, names)), Fields::Help) => return fields_help(output, verb, names),
            (Some(_), _) => {}
            (None, _) => return Err(no_rows(&cli, fields)),
        }
    }
    match cli.verb {
        None => scan::run(&cli.scan, index_dir, output)
            .map_err(|failure| mistyped(cli.scan.walk.path.as_deref(), failure)),
        Some(Verb::Scan(args)) => scan::run(&args, index_dir, output),
        Some(Verb::Top(args)) => query::top(&args, index_dir, output),
        Some(Verb::Tree(args)) => query::tree(&args, index_dir, output),
        Some(Verb::ByType(args)) => query::by_type(&args, index_dir, output),
        Some(Verb::Stale(args)) => query::stale(&args, index_dir, output),
        Some(Verb::Caches(args)) => query::caches(&args, index_dir, output),
        Some(Verb::Summary(args)) => summary::run(&args, index_dir, output),
        Some(Verb::Diff(args)) => diff::run(&args, index_dir, output),
        Some(Verb::Explain(args)) => explain::run(&args, index_dir, output),
        Some(Verb::Clean(args)) => clean::run(&args, index_dir, output),
        Some(Verb::Query(args)) => sql::run(&args, index_dir, output),
        Some(Verb::Schema(args)) => schema::run(&args, index_dir, output),
        Some(Verb::Scans(args)) => scans::run(&args, index_dir, output),
        Some(Verb::Rescan(args)) => rescan::run(&args, index_dir, output),
        Some(Verb::Export(args)) => export::run(&args, cli.output.format, index_dir, output),
        Some(Verb::Import(args)) => import::run(&args, index_dir, output),
        Some(Verb::Render(args)) => render::run(
            &args,
            cli.output.format,
            cli.output.json || cli.output.plain,
            index_dir,
            output,
        ),
        Some(Verb::View(args)) => view::run(&args, index_dir, output),
        // The server runs from main, which owns stdin and stdout; a verb
        // run for a tool never starts another.
        Some(Verb::Mcp(_)) => Err(Failure::new(
            Exit::Usage,
            "usage",
            "duscope mcp runs from the command line, not inside the server",
        )
        .hint("Run duscope mcp --roots DIR from the MCP client's configuration")),
        Some(Verb::Agent(args)) => crate::agent::run(&args, output),
        Some(Verb::Man) => man::run(),
        Some(Verb::Completions(args)) => completions::run(args.shell),
    }
}

/// What a verb that writes text of its own, which no output flag
/// describes, writes: `agent`, `man`, `completions` and `mcp`.
pub fn own_text(verb: Option<&Verb>) -> Option<OwnText> {
    let own = |verb, does| OwnText {
        verb,
        does,
        json_errors: false,
    };
    match verb? {
        Verb::Agent(args) if args.skill => Some(OwnText {
            json_errors: true,
            ..own("agent --skill", "lists the files it writes")
        }),
        Verb::Agent(_) => Some(own("agent", "prints the briefing as Markdown")),
        Verb::Man => Some(own("man", "prints the manual page in roff")),
        Verb::Completions(_) => Some(own("completions", "prints a shell's completion script")),
        Verb::Mcp(_) => Some(own("mcp", "speaks MCP on stdin and stdout")),
        _ => None,
    }
}

/// A verb that writes text of its own, and what it writes.
#[derive(Debug, Clone, Copy)]
pub struct OwnText {
    /// The verb.
    pub verb: &'static str,
    /// What it writes, as a sentence's predicate.
    pub does: &'static str,
    /// Whether `--json` (or `--format json`) is taken: `agent --skill`'s
    /// answer (`written`, the files it wrote) and failures are then
    /// envelopes.
    pub json_errors: bool,
}

/// Refuses the output flags `does`'s verb cannot honour, which name a
/// format, a file, the fields or the records of an answer it does not give:
/// `usage`, rather than an answer in another format than the one asked for
/// (`--json` getting Markdown). `mcp` takes `--max-chars`, which caps its
/// tools' results; `agent --skill` takes `--json`, for its answer and
/// failures.
pub fn refuse_output_flags(output: &OutputArgs, does: OwnText) -> Result<(), Failure> {
    let json = |format: Option<FormatArg>| does.json_errors && format == Some(FormatArg::Json);
    let given = [
        ("--json", output.json && !does.json_errors),
        ("--plain", output.plain),
        ("--format", output.format.is_some() && !json(output.format)),
        ("-o", output.output.is_some()),
        (
            "--max-chars",
            output.max_chars.is_some() && does.verb != "mcp",
        ),
        ("--fields", output.fields.is_some()),
        ("--detail", output.detail),
        ("--header", output.header),
        ("-0", output.null),
    ];
    match given.iter().find(|(_, given)| *given) {
        Some((flag, _)) => Err(Failure::new(
            Exit::Usage,
            "usage",
            format!("{} {}, and takes no {flag}", does.verb, does.does),
        )
        .hint(format!("Run duscope {} without {flag}", does.verb))),
        None => Ok(()),
    }
}

/// The verb `cli` names as `--fields` errors name it, and the fields of
/// the rows it lists; `None` for a verb that lists none: one that answers
/// one object (`explain PATH`, `summary`, `schema`), a plan (`clean`), a
/// statement's rows (`query`), a file (`export`, `render`), the viewer or
/// text of its own.
fn row_fields(cli: &Cli) -> Option<(&'static str, &'static [&'static str])> {
    Some(match &cli.verb {
        None | Some(Verb::Scan(_)) => ("scan", TopEntry::NAMES),
        Some(Verb::Top(_)) => ("top", TopEntry::NAMES),
        Some(Verb::Tree(_)) => ("tree", TreeEntry::NAMES),
        Some(Verb::ByType(_)) => ("by-type", ByTypeEntry::NAMES),
        Some(Verb::Stale(_)) => ("stale", StaleEntry::NAMES),
        Some(Verb::Caches(args)) if args.by_project => ("caches --by-project", ProjectEntry::NAMES),
        Some(Verb::Caches(_)) => ("caches", CacheEntry::NAMES),
        Some(Verb::Diff(_)) => ("diff", DiffEntry::NAMES),
        Some(Verb::Rescan(_)) => ("rescan", TopEntry::NAMES),
        Some(Verb::Import(_)) => ("import", TopEntry::NAMES),
        Some(Verb::Scans(args)) if args.prune => ("scans --prune", PrunedEntry::NAMES),
        Some(Verb::Scans(args)) if args.check.is_some() => ("scans --check", CheckedEntry::NAMES),
        Some(Verb::Scans(_)) => ("scans", SavedScanEntry::NAMES),
        Some(Verb::Explain(args)) if args.errors.is_some() => {
            ("explain --errors", ScanErrorEntry::NAMES)
        }
        _ => return None,
    })
}

/// `--fields help`: the fields of `verb`'s rows, one name a line; under
/// JSON an envelope, the shared fields with the verb and the names.
fn fields_help(output: &Output, verb: &str, names: &'static [&'static str]) -> Result<(), Failure> {
    /// `--fields help --json`'s envelope.
    #[derive(Serialize)]
    struct Listed<'a> {
        ok: bool,
        schema_version: &'static str,
        tool: Tool,
        command: &'a str,
        fields: &'static [&'static str],
        warnings: Vec<Warning>,
        next: Vec<String>,
    }
    if output.is_json() {
        let listed = Listed {
            ok: true,
            schema_version: SCHEMA_VERSION,
            tool: Tool::CURRENT,
            command: verb,
            fields: names,
            warnings: Vec::new(),
            next: Vec::new(),
        };
        // A `result` line under ndjson.
        output.answer(&listed)
    } else {
        output.sink(|out| names.iter().try_for_each(|name| writeln!(out, "{name}")))
    }
}

/// `--fields` or `--detail` given to a verb that lists no rows.
fn no_rows(cli: &Cli, fields: &Fields) -> Failure {
    let flag = if matches!(fields, Fields::Detail) {
        "--detail"
    } else {
        "--fields"
    };
    let verb = match &cli.verb {
        Some(Verb::Explain(_)) => "explain PATH",
        Some(verb) => verb_name(verb),
        None => "scan",
    };
    Failure::new(
        Exit::Usage,
        "usage",
        format!("{verb} lists no rows, whose fields {flag} would choose"),
    )
    .hint(format!(
        "Run duscope {} without {flag}",
        verb.split(' ').next().unwrap_or(verb)
    ))
}

/// The name a verb is typed by.
fn verb_name(verb: &Verb) -> &'static str {
    match verb {
        Verb::Scan(_) => "scan",
        Verb::Top(_) => "top",
        Verb::Tree(_) => "tree",
        Verb::ByType(_) => "by-type",
        Verb::Stale(_) => "stale",
        Verb::Caches(_) => "caches",
        Verb::Summary(_) => "summary",
        Verb::Diff(_) => "diff",
        Verb::Explain(_) => "explain",
        Verb::Clean(_) => "clean",
        Verb::Query(_) => "query",
        Verb::View(_) => "view",
        Verb::Schema(_) => "schema",
        Verb::Scans(_) => "scans",
        Verb::Rescan(_) => "rescan",
        Verb::Export(_) => "export",
        Verb::Import(_) => "import",
        Verb::Render(_) => "render",
        Verb::Mcp(_) => "mcp",
        Verb::Agent(_) => "agent",
        Verb::Man => "man",
        Verb::Completions(_) => "completions",
    }
}

/// The failure of `duscope WORD`, a scan without a verb, as `usage` where
/// the scan found no WORD and WORD reads as a mistyped verb: a bare name, no
/// `/` in it, within two edits of a verb's name (`duscope tpo`). A path with
/// a `/` (`./tpo`), or one further from every verb, keeps the scan's
/// `scan_not_found`, as does every other failure.
fn mistyped(path: Option<&std::path::Path>, failure: Failure) -> Failure {
    let Some(word) = path.and_then(std::path::Path::to_str) else {
        return failure;
    };
    // The walk's failure for a root that is not there.
    let missing = format!("{word} does not exist");
    if word.contains('/') || failure.code != "scan_not_found" || failure.message != missing {
        return failure;
    }
    let command = Cli::command();
    let closest = visible_verbs(&command)
        .map(|verb| (edits(word, verb.get_name()), verb.get_name().to_owned()))
        .filter(|(n, _)| *n <= 2)
        .min_by_key(|(n, _)| *n);
    match closest {
        Some((_, verb)) => Failure::new(
            Exit::Usage,
            "usage",
            format!("{word} is neither a verb nor a path"),
        )
        .hint(format!("Run duscope {verb}")),
        None => failure,
    }
}

/// The Levenshtein distance between `a` and `b`, by character.
fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (above + 1)
                .min(row[j] + 1)
                .min(diagonal + usize::from(ca != *cb));
            diagonal = above;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Exit, Failure, edits, mistyped};

    #[test]
    fn p5_cli_09_a_missing_bare_word_near_a_verb_is_a_mistyped_verb() {
        assert_eq!(edits("tpo", "top"), 2);
        assert_eq!(edits("scna", "scan"), 2);
        assert_eq!(edits("tree", "tree"), 0);
        assert_eq!(edits("", "man"), 3);
        assert_eq!(edits("bytype", "by-type"), 1);
        // The walk's failure for a root that is not there.
        let missing = |word: &str| {
            Failure::new(
                Exit::NotFound,
                "scan_not_found",
                format!("{word} does not exist"),
            )
        };
        let read = |word: &str| mistyped(Some(Path::new(word)), missing(word));
        let failure = read("tpo");
        assert_eq!(failure.code, "usage");
        assert_eq!(failure.message, "tpo is neither a verb nor a path");
        assert_eq!(failure.hint.as_deref(), Some("Run duscope top"));
        assert_eq!(read("stael").hint.as_deref(), Some("Run duscope stale"));
        // A path with a slash, or one further from every verb, keeps the
        // scan's failure, as does another failure.
        for word in ["./tpo", "tpo/", "quarterly-reports"] {
            assert_eq!(read(word).code, "scan_not_found", "{word}");
        }
        let denied = Failure::new(Exit::Permission, "permission_denied", "permission denied");
        assert_eq!(
            mistyped(Some(Path::new("tpo")), denied).code,
            "permission_denied"
        );
        assert_eq!(mistyped(None, missing("tpo")).code, "scan_not_found");
    }
}
