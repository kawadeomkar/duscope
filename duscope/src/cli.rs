//! The command line: verbs, flags and their parsing.
//!
//! `duscope` alone, or with only the flags of `scan`, scans the current
//! directory. Flag names follow the conventions appendix: kebab-case,
//! GNU-style, short flags only where `du` users expect them, a `--no-` twin
//! only for a flag that is on by default, hidden test-only flags marked so.
//!
//! The doc comments of the argument structs are the help text, shown as
//! written, so they carry no Markdown.

// Help text is plain text, and a flag struct is a set of switches.
#![allow(clippy::doc_markdown, clippy::struct_excessive_bools)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::builder::TypedValueParser as _;
use clap::parser::ValueSource;
use clap::{ArgAction, ArgMatches, Args, Parser, Subcommand, ValueEnum};
use duscope_core::config::{Config, Setting};
use duscope_core::query::timegrammar;
use duscope_treemap::packs::Pack;

use crate::log::Verbosity;
use crate::out::{FormatArg, OutputArgs};
use crate::verbs::{Exit, Failure};

/// Fast, queryable disk-usage analyzer.
#[derive(Debug, Parser)]
#[command(
    name = "duscope",
    version,
    about = "Fast, queryable disk-usage analyzer",
    long_about = "Fast, queryable disk-usage analyzer: a parallel scanner, queries over\n\
                  its result, and a treemap in the terminal.\n\n\
                  Without a verb, duscope scans the given path, or the current directory.",
    // The flags before a verb are scan's, and main refuses them with a
    // verb; clap's own setting for that would refuse the output flags too,
    // which are global.
    override_usage = "duscope [OPTIONS] [PATH]\n       duscope <VERB>",
    subcommand_value_name = "VERB",
    subcommand_help_heading = "Verbs"
)]
pub struct Cli {
    /// The verb; `scan` when none is given.
    #[command(subcommand)]
    pub verb: Option<Verb>,
    /// `scan`'s arguments, for `duscope [PATH]` without a verb.
    #[command(flatten)]
    pub scan: ScanArgs,
    /// How the result is written, before or after the verb.
    #[command(flatten)]
    pub output: OutputArgs,
    /// The configuration file and what goes to stderr, before or after the
    /// verb.
    #[command(flatten)]
    pub global: GlobalArgs,
}

impl Cli {
    /// The list flags of the verb, for a verb that lists.
    pub fn query_args(&self) -> Option<&QueryArgs> {
        match &self.verb {
            Some(Verb::Top(a)) => Some(&a.query),
            Some(Verb::Tree(a)) => Some(&a.query),
            Some(Verb::ByType(a)) => Some(&a.query),
            Some(Verb::Stale(a)) => Some(&a.query),
            Some(Verb::Caches(a)) => Some(&a.query),
            _ => None,
        }
    }

    /// Whether the verb was asked for every row (`--all`).
    pub fn wants_all(&self) -> bool {
        match &self.verb {
            Some(Verb::Diff(a)) => a.all,
            _ => self.query_args().is_some_and(|q| q.all),
        }
    }

    /// The flags of the scan the verb runs, for a verb that scans.
    fn walk_args_mut(&mut self) -> Option<&mut WalkArgs> {
        match &mut self.verb {
            None => Some(&mut self.scan.walk),
            Some(
                Verb::Scan(ScanArgs { walk, .. })
                | Verb::View(ViewArgs { walk, .. })
                | Verb::Top(TopArgs { walk, .. })
                | Verb::Tree(TreeArgs { walk, .. })
                | Verb::ByType(ByTypeArgs { walk, .. })
                | Verb::Stale(StaleArgs { walk, .. })
                | Verb::Caches(CachesArgs { walk, .. })
                | Verb::Summary(SummaryArgs { walk, .. })
                | Verb::Query(SqlArgs { walk, .. })
                | Verb::Export(ExportArgs { walk, .. })
                | Verb::Render(RenderArgs { walk, .. }),
            ) => Some(walk),
            Some(_) => None,
        }
    }

    /// `--theme`, for a verb that draws the map.
    fn theme_mut(&mut self) -> Option<&mut Option<Theme>> {
        match &mut self.verb {
            None => Some(&mut self.scan.theme),
            Some(
                Verb::Scan(ScanArgs { theme, .. })
                | Verb::View(ViewArgs { theme, .. })
                | Verb::Render(RenderArgs { theme, .. }),
            ) => Some(theme),
            Some(_) => None,
        }
    }
}

/// The variables that stand in for a flag not given: `DUSCOPE_INDEX_DIR`
/// for `--index-dir`, `DUSCOPE_THREADS` for `--threads` and `DUSCOPE_THEME`
/// for `--theme`, each read through `var` (`std::env::var_os` in the
/// binary) where the verb has the flag. A variable exported but empty is
/// unset, as every `DUSCOPE_` variable is. clap's own reading of a
/// variable takes an empty one as a value given, and duscope cannot unset
/// one before clap reads it (`remove_var` is unsafe), so these are read
/// here, after clap, and a value refused names the variable, not the flag.
pub fn apply_environment(
    cli: &mut Cli,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<(), String> {
    let set = |name: &str| var(name).filter(|value| !value.is_empty());
    if cli.global.index_dir.is_none() {
        cli.global.index_dir = set("DUSCOPE_INDEX_DIR").map(PathBuf::from);
    }
    if let Some(walk) = cli.walk_args_mut()
        && walk.threads.is_none()
        && let Some(threads) = set("DUSCOPE_THREADS")
    {
        let text = threads.to_string_lossy();
        walk.threads =
            Some(parse_threads(&text).map_err(|why| format!("DUSCOPE_THREADS={text}: {why}"))?);
    }
    if let Some(theme) = cli.theme_mut()
        && theme.is_none()
    {
        *theme = set("DUSCOPE_THEME").map(|name| Theme {
            name,
            from: Origin::Variable,
        });
    }
    Ok(())
}

/// What a configuration error tells people to do: every error the
/// configuration file is the cause of carries it, and duscope reports an
/// error that carries it as the flags and the environment ask, never as the
/// file's own `format` does.
pub const CONFIG_HINT: &str = "Fix the configuration file, or run duscope with --config none";

/// A value from the configuration file, with where it is (`file:line:
/// [defaults] key`), for an error about it that a verb raises where it uses
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Configured<T> {
    /// The value.
    pub value: T,
    /// `config.toml:line: [defaults] key`.
    pub at: String,
}

impl<T> Configured<T> {
    /// The value at `line` of `config`'s `[defaults] key`.
    fn new(config: &Config, key: &str, line: usize, value: T) -> Configured<T> {
        Configured {
            value,
            at: format!("{}: [defaults] {key}", config.at(line)),
        }
    }

    /// The usage error of a verb that cannot use the value, `why`: it names
    /// the file and line, never a flag nobody typed. A tool call's reply
    /// names the file's role alone.
    pub fn refused(&self, why: &str) -> Failure {
        configuration_error(&self.at, why)
    }
}

/// A usage error about the configuration file's value at `at`.
fn configuration_error(at: &str, why: &str) -> Failure {
    let failure = Failure::new(Exit::Usage, "usage", format!("{at}: {why}")).hint(CONFIG_HINT);
    crate::verbs::mcp::unquoted(failure, crate::verbs::mcp::CONFIGURATION)
}

/// A theme as given: a pack's name or a theme file's path, and where it
/// came from, which an error about it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// The pack's name or the file's path.
    pub name: OsString,
    /// Where it was given.
    pub from: Origin,
}

/// Where a value that a flag also takes was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// The flag.
    Flag,
    /// The flag's variable (`DUSCOPE_THEME`).
    Variable,
    /// The configuration file, at `config.toml:line: [defaults] key`.
    File(String),
}

impl Theme {
    /// Whether it was named with `--theme`.
    pub fn typed(&self) -> bool {
        self.from == Origin::Flag
    }

    /// The usage error of a theme that cannot be used, `why` (which starts
    /// with the name or the file's path): it names where the theme was
    /// given, and how to give another.
    pub fn refused(&self, why: &str) -> Failure {
        let usage = |message: String| Failure::new(Exit::Usage, "usage", message);
        match &self.from {
            Origin::Flag => usage(format!("--theme {why}")).hint(
                "Run duscope scan --theme with mocha, tokyo-night, dracula, gruvbox, light, terminal-native, no-color or a theme file",
            ),
            Origin::Variable => usage(format!("DUSCOPE_THEME={why}")).hint(
                "Set DUSCOPE_THEME to mocha, tokyo-night, dracula, gruvbox, light, terminal-native, no-color or a theme file, or unset it",
            ),
            Origin::File(at) => configuration_error(at, why),
        }
    }
}

/// The flags every verb takes before or after its name, beside the output
/// flags: the configuration file and how much goes to stderr.
#[derive(Debug, Clone, Default, Args)]
#[command(next_help_heading = "Output")]
pub struct GlobalArgs {
    /// The configuration file, or none for the built-in defaults
    ///
    /// Default: DUSCOPE_CONFIG, else $XDG_CONFIG_HOME/duscope/config.toml
    #[arg(
        long,
        global = true,
        value_name = "FILE",
        value_parser = clap::builder::OsStringValueParser::new().try_map(config_file)
    )]
    pub config: Option<OsString>,

    /// Print phase timings to stderr; -vv adds each volume and the workers
    #[arg(short = 'v', long, global = true, action = ArgAction::Count, conflicts_with = "quiet")]
    pub verbose: u8,

    /// Print each directory's errors to stderr as they happen
    #[arg(long, global = true, conflicts_with = "quiet")]
    pub debug: bool,

    /// Don't print warnings to stderr
    #[arg(short = 'q', long, global = true)]
    pub quiet: bool,

    /// Where saved scans are kept
    ///
    /// Default: DUSCOPE_INDEX_DIR, else $XDG_CACHE_HOME/duscope, else in the platform's cache
    /// directory
    #[arg(long, global = true, value_name = "DIR")]
    pub index_dir: Option<PathBuf>,
}

impl GlobalArgs {
    /// What `-q`, `-v`, `-vv` and `--debug` ask of the logger.
    pub fn verbosity(&self) -> Verbosity {
        if self.debug {
            Verbosity::Debug
        } else if self.quiet {
            Verbosity::Quiet
        } else {
            match self.verbose {
                0 => Verbosity::Normal,
                1 => Verbosity::Verbose,
                _ => Verbosity::VeryVerbose,
            }
        }
    }
}

/// The verbs `--help` lists, in its order, which the man page and the agent
/// briefing describe: the subcommands but the hidden ones and clap's `help`.
pub fn visible_verbs(command: &clap::Command) -> impl Iterator<Item = &clap::Command> {
    command
        .get_subcommands()
        .filter(|verb| !verb.is_hide_set() && verb.get_name() != "help")
}

/// The verbs and utilities.
#[derive(Debug, Subcommand)]
pub enum Verb {
    /// Scan a tree and show where its space goes
    Scan(ScanArgs),
    /// The largest directories or files under a path
    #[command(long_about = "The largest directories or files under a path.\n\n\
                           A directory that holds a child directory of 80% or more of its\n\
                           bytes is listed as that child, up to three levels down\n\
                           (cut-through). The filters judge the row listed, never a directory\n\
                           passed, so a directory that matches them is left out when the one\n\
                           it is listed as does not: --min-size 90M leaves out a directory of\n\
                           100 MiB listed as its child of 85 MiB. Only --exclude judges the\n\
                           directories above a row too: it leaves out a directory with\n\
                           everything in it. --no-cut-through lists and judges each\n\
                           directory itself.\n\n\
                           With --files each hard link of a file is a row at the file's full\n\
                           size, so the rows of one file add up to more than it takes;\n\
                           duscope explain PATH says what deleting a path frees.")]
    Top(TopArgs),
    /// A depth-limited tree with sizes and percentages
    Tree(TreeArgs),
    /// Bytes and counts by file class, with the largest examples
    #[command(
        long_about = "Bytes and counts by file class, with the largest examples.\n\n\
                      Each file, symbolic link or other entry that is not a directory is\n\
                      in one class; a directory's own bytes are in none, and no class\n\
                      holds directories. So the classes add up to less than the path's\n\
                      total by its directories' own bytes: on ext4 4 KiB or more each,\n\
                      on APFS none on disk, and their length with --size apparent."
    )]
    ByType(ByTypeArgs),
    /// Large files neither modified nor changed (ctime) for a while
    #[command(
        long_about = "Large files neither modified nor changed (ctime) for a while.\n\n\
                      A file is listed when its modification time and its change time\n\
                      (ctime) are both older than --older-than (180d by default), and\n\
                      with --atime its access time too. A file restored, or copied with\n\
                      its times kept, has a new change time and is not listed, whatever\n\
                      its modification time. For the modification time alone:\n\
                      duscope top --files --older-than AGE\n\n\
                      Each hard link of a file is a row at the file's full size, so the\n\
                      rows of one file add up to more than it takes; duscope explain\n\
                      PATH says what deleting a path frees."
    )]
    Stale(StaleArgs),
    /// Regenerable caches (node_modules, target, .venv, …) and their projects
    Caches(CachesArgs),
    /// A scan's totals: per volume, as du counts them, and what it left unfound
    Summary(SummaryArgs),
    /// What changed between two saved scans of one tree
    Diff(DiffArgs),
    /// Facts about one path: links, clones, what deleting it frees, caches, git
    Explain(ExplainArgs),
    /// Move paths to the Trash: a plan first; nothing moves until --yes or a typed yes
    Clean(CleanArgs),
    /// One read-only SQL statement over a saved scan's tables
    Query(SqlArgs),
    /// The treemap in the interactive viewer, on a saved scan or a new one
    View(ViewArgs),
    /// The index's tables and columns, and each verb's envelope schema
    Schema(SchemaArgs),
    /// List, prune or check the saved scans
    Scans(ScansArgs),
    /// Scan a saved scan's root again, with the options it was scanned with
    Rescan(RescanArgs),
    /// Write a saved scan for other tools, in the format --format names
    #[command(
        after_help = "Every format is data for another tool, its names byte for byte, and none\n\
                      goes to a terminal (stdout, or -o /dev/tty): -o FILE or a pipe takes it"
    )]
    Export(ExportArgs),
    /// Save a tree that ncdu, gdu or GrandPerspective wrote as a scan
    #[command(
        after_help = "An import holds what its file held. It holds no change time, which no format\n\
                      holds, and no access or creation time: --time ctime refuses it, and stale\n\
                      judges its modification times alone and says so. ncdu writes modification\n\
                      times, owners and modes only under -e (ncdu -e -o FILE): an import of an\n\
                      export without them refuses every age question (stale, --older-than,\n\
                      --newer-than, --since, --until, --sort mtime) and export --format qdirstat.\n\
                      A hard link whose file gives no link count (ncdu 1) has none. A .gpscan holds\n\
                      one size, in the measure it names, logical (apparent) or physical\n\
                      (allocated), which stands for both; one measured by tally is refused."
    )]
    Import(ImportArgs),
    /// Draw the treemap as a picture, --format svg or png, at any size
    Render(RenderArgs),
    /// Serve the saved scans to an MCP client over stdin and stdout
    #[command(
        after_help = "The log goes to stderr: warnings by default, -q errors alone,\n\
                      -v what the server does, --debug every message.\n\
                      It speaks MCP on stdin and stdout: --json, --plain, --format, -o,\n\
                      --fields, --detail, --header and -0 are refused, the error on stderr"
    )]
    Mcp(McpArgs),
    /// Print the briefing an AI agent reads before it uses duscope
    #[command(after_help = concat!(
        "It prints text of its own, to stdout: --json, --plain, --format, -o,\n",
        "--max-chars, --fields, --detail, --header and -0 are refused, but --json\n",
        "with --skill, whose answer (the files written) and errors are then envelopes"
    ))]
    Agent(AgentArgs),
    /// Print the manual page, in roff, to stdout
    #[command(after_help = TEXT_OF_ITS_OWN)]
    Man,
    /// Print the completion script for a shell to stdout
    #[command(after_help = TEXT_OF_ITS_OWN)]
    Completions(CompletionsArgs),
}

/// What `man` and `completions` say of the output flags, which they
/// refuse: they print text of their own (`agent` says it with `--skill`'s
/// exception).
const TEXT_OF_ITS_OWN: &str = concat!(
    "It prints text of its own, to stdout: --json, --plain, --format, -o,\n",
    "--max-chars, --fields, --detail, --header and -0 are refused"
);

/// `explain`'s arguments.
#[derive(Debug, Clone, Args)]
pub struct ExplainArgs {
    /// The path (default: the current directory)
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// List the directories and entries a saved scan could not read
    #[arg(long, value_name = "SCAN", conflicts_with = "path")]
    pub errors: Option<String>,

    /// Size the extents the files under the path share (btrfs and XFS reflinks)
    ///
    /// Opens each file read-only for its extent map, without reading the file
    ///
    /// Where the scan recorded clone ids (APFS), those answer instead
    ///
    /// --clones, its former name, works until the next minor release, with a warning
    #[arg(long, alias = "clones", conflicts_with = "errors")]
    pub extents: bool,

    /// The saved scan to read: latest, an id prefix, or an index file
    ///
    /// Default: the newest saved scan that holds the path, else a fresh stat
    #[arg(long, value_name = "SCAN", help_heading = "Saved scans")]
    pub scan: Option<String>,

    /// How old a saved scan may be before a warning (h, d, w, y; default 7d)
    #[arg(long, value_name = "AGE", help_heading = "Saved scans")]
    pub max_age: Option<String>,

    /// Read this index file although it is outside the index directory (repeatable)
    ///
    /// Outside the index directory, only the files --trust names are read
    #[arg(long, value_name = "FILE", help_heading = "Saved scans")]
    pub trust: Vec<PathBuf>,

    /// The instant "now" is, for tests
    // test-only
    #[arg(long, hide = true, value_name = "RFC3339")]
    pub test_now: Option<String>,

    /// The configuration file's `[caches] extra`, merged over the vendored
    /// cache rules.
    #[arg(skip)]
    pub caches_extra: Option<PathBuf>,

    /// Where `caches_extra` is in the configuration file (`file:line`), for
    /// an error about it.
    #[arg(skip)]
    pub caches_extra_at: Option<String>,
}

/// `clean`'s arguments: what to move to the Trash or delete, named by path
/// or by a handle from `explain --json`, and whether to act.
#[derive(Debug, Clone, Args)]
pub struct CleanArgs {
    /// The paths to move to the Trash (or delete, with --permanent)
    #[arg(value_name = "PATH", required_unless_present = "from")]
    pub paths: Vec<PathBuf>,

    /// An entry explain --json examined, by its handle (repeatable)
    ///
    /// Valid for fifteen minutes, while the path holds the entry as the scan saw it
    #[arg(long = "from", value_name = "HANDLE")]
    pub from: Vec<String>,

    /// Act on the plan without asking; without it, only a yes typed at a terminal acts
    #[arg(long, help_heading = "Clean")]
    pub yes: bool,

    /// Delete the items rather than move them to the Trash; nothing brings them back
    ///
    /// Each item is checked to be what the plan saw just before it goes
    ///
    /// A directory goes with all under it, never through a link or across a mount
    #[arg(long, help_heading = "Clean")]
    pub permanent: bool,

    /// Act only if the plan frees within 1% of N bytes (its total_frees_bytes)
    ///
    /// Otherwise nothing is touched and clean fails with expectation_mismatch
    ///
    /// An item changed since the saved scan counts as it is now
    #[arg(long, value_parser = parse_size, value_name = "N", help_heading = "Clean")]
    pub expect_bytes: Option<u64>,

    /// What each --from item must free, within 1%, in their order: one per handle
    // Server-only, as duscope_delete's expect_bytes: never typed, so hidden.
    #[arg(long, hide = true, value_parser = parse_size, value_name = "N",
          requires = "from", conflicts_with_all = ["paths", "expect_bytes"])]
    pub expect_item_bytes: Vec<u64>,

    /// Answer the plan and stop, with no prompt and no confirmation_required
    // Server-only, as duscope_delete's dry_run: never typed, so hidden.
    #[arg(long, hide = true, conflicts_with = "yes")]
    pub dry_run: bool,

    /// Never ask: without --yes, answer confirmation_required
    #[arg(long, help_heading = "Clean")]
    pub no_input: bool,

    /// Move what is not refused, rather than nothing
    #[arg(long, help_heading = "Clean")]
    pub skip_refused: bool,

    /// The saved scan the sizes come from: latest, an id prefix or an index file
    ///
    /// Default: the newest saved scan that holds the first item; clean needs one
    ///
    /// Given only --from handles, the saved scan explain read for them
    ///
    /// An item changed since that scan is measured from the tree (changed_since_scan)
    #[arg(long, value_name = "SCAN", help_heading = "Saved scans")]
    pub scan: Option<String>,

    /// How old a saved scan may be before a warning (h, d, w, y; default 7d)
    #[arg(long, value_name = "AGE", help_heading = "Saved scans")]
    pub max_age: Option<String>,

    /// Read this index file although it is outside the index directory (repeatable)
    ///
    /// Outside the index directory, only the files --trust names are read
    #[arg(long, value_name = "FILE", help_heading = "Saved scans")]
    pub trust: Vec<PathBuf>,

    /// The instant "now" is, for tests
    // test-only
    #[arg(long, hide = true, value_name = "RFC3339")]
    pub test_now: Option<String>,

    /// The configuration file's `[caches] extra`, merged over the vendored
    /// cache rules.
    #[arg(skip)]
    pub caches_extra: Option<PathBuf>,

    /// Where `caches_extra` is in the configuration file (`file:line`), for
    /// an error about it.
    #[arg(skip)]
    pub caches_extra_at: Option<String>,
}

/// `scans`' arguments.
#[derive(Debug, Clone, Args)]
pub struct ScansArgs {
    /// List only the scans of these directories and of directories under them
    #[arg(value_name = "PATH", conflicts_with_all = ["prune", "check"])]
    pub paths: Vec<PathBuf>,

    /// Remove saved scans past keeping, and stray temporary files
    ///
    /// Keeps the five newest scans of each root and any under seven days old
    ///
    /// Removes every scan of an older index version, which it cannot read
    #[arg(long, conflicts_with = "check")]
    pub prune: bool,

    /// Check a saved scan's file for damage, and its tree for changes since
    ///
    /// Holds every row to the layout, and each directory's totals to its rows
    ///
    /// Exit 5 (index_corrupt) at the first row that breaks them
    ///
    /// Then reads each directory again: exit 1 (index_stale) if one changed
    #[arg(long, value_name = "SCAN")]
    pub check: Option<String>,

    /// Read this index file although it is outside the index directory (repeatable)
    ///
    /// Outside the index directory, only the files --trust names are read
    #[arg(long, value_name = "FILE", requires = "check")]
    pub trust: Vec<PathBuf>,

    /// The instant "now" is, for tests
    // test-only
    #[arg(long, hide = true, value_name = "RFC3339")]
    pub test_now: Option<String>,
}

/// Which saved scan a query verb reads, and whether it may scan instead.
#[derive(Debug, Clone, Default, Args)]
#[command(next_help_heading = "Saved scans")]
pub struct IndexArgs {
    /// The saved scan to read: latest, an id prefix, or an index file
    ///
    /// Default: the newest saved scan that holds the path, else a new scan
    #[arg(long, value_name = "SCAN")]
    pub scan: Option<String>,

    /// Read this index file although it is outside the index directory (repeatable)
    ///
    /// Outside the index directory, only the files --trust names are read
    #[arg(long, value_name = "FILE")]
    pub trust: Vec<PathBuf>,

    /// Don't save the scan run when no saved scan holds the path
    #[arg(long)]
    pub no_save: bool,

    /// Don't scan when no saved scan holds the path; fail instead
    #[arg(long, conflicts_with = "no_save")]
    pub no_scan: bool,

    /// How old a saved scan may be before a warning (h, d, w, y; default 7d)
    #[arg(long, value_name = "AGE")]
    pub max_age: Option<String>,
}

/// `completions`' arguments.
#[derive(Debug, Clone, Args)]
pub struct CompletionsArgs {
    /// The shell
    #[arg(value_enum, value_name = "SHELL")]
    pub shell: clap_complete::Shell,
}

/// How a scan reads the tree: the flags every verb takes for the scan it
/// runs.
#[derive(Debug, Clone, Args)]
#[command(next_help_heading = "Scan")]
pub struct WalkArgs {
    /// The tree to read (default: the current directory)
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Worker threads (default: DUSCOPE_THREADS, else the platform's, from its thread sweep)
    #[arg(long, value_parser = parse_threads, value_name = "N")]
    pub threads: Option<usize>,

    /// Stay on the root's mount
    #[arg(short = 'x', long)]
    pub one_file_system: bool,

    /// Enter network filesystems (NFS, SMB, FUSE, …)
    #[arg(long)]
    pub include_network: bool,

    /// Follow symbolic links
    #[arg(long)]
    pub follow_symlinks: bool,

    /// The size shown: bytes on disk or apparent length
    #[arg(long, value_enum, value_name = "KIND")]
    pub size: Option<SizeKind>,

    /// Show apparent sizes (--size apparent)
    #[arg(long, conflicts_with = "size")]
    pub apparent_size: bool,

    /// The attributes to collect: full adds atime, btime, mode, uid and gid
    #[arg(long, value_enum, default_value_t = AttrsArg::Basic, value_name = "SET")]
    pub attrs: AttrsArg,

    /// Count APFS clones once (on by default)
    #[arg(long, overrides_with = "no_clones")]
    pub clones: bool,

    /// Count every clone in full
    #[arg(long, overrides_with = "clones")]
    pub no_clones: bool,

    /// Leave out paths matching the patterns in FILE, one a line
    ///
    /// Each read as --exclude reads its value
    ///
    /// Blank lines and lines starting with # are skipped
    #[arg(long, value_name = "FILE")]
    pub exclude_from: Vec<PathBuf>,

    /// Leave out what these gitignore files ignore
    #[arg(long, value_name = "FILE")]
    pub ignore_from: Vec<PathBuf>,

    /// Don't enter cache directories (node_modules, target, .venv, …)
    #[arg(long)]
    pub exclude_caches: bool,

    /// Don't enter ~/Library/Containers or ~/Library/Group Containers
    #[arg(long)]
    pub skip_containers: bool,

    /// Read every directory with this provider
    // test-only
    #[arg(long, value_enum, hide = true)]
    pub provider: Option<ProviderArg>,

    /// The instant "now" is, for tests
    // test-only
    #[arg(long, hide = true, value_name = "RFC3339")]
    pub test_now: Option<String>,

    /// The configuration file's `[excludes] patterns`, which every scan
    /// leaves out beside `--exclude`.
    #[arg(skip)]
    pub config_excludes: Vec<String>,

    /// Where each of `config_excludes` is in the configuration file
    /// (`file:line`), for an error about it.
    #[arg(skip)]
    pub config_excludes_at: Vec<String>,

    /// The configuration file's `[classes] extra`, merged over the vendored
    /// classes unless `--classes` names a table.
    #[arg(skip)]
    pub classes_extra: Option<PathBuf>,

    /// Where `classes_extra` is in the configuration file (`file:line`), for
    /// an error about it.
    #[arg(skip)]
    pub classes_extra_at: Option<String>,

    /// The configuration file's `[caches] extra`, merged over the vendored
    /// cache rules.
    #[arg(skip)]
    pub caches_extra: Option<PathBuf>,

    /// Where `caches_extra` is in the configuration file (`file:line`), for
    /// an error about it.
    #[arg(skip)]
    pub caches_extra_at: Option<String>,
}

/// The flags of the list verbs: what to show and how to filter it.
#[derive(Debug, Clone, Args)]
#[command(next_help_heading = "Filters")]
pub struct QueryArgs {
    /// Rows to show: 25 by default, at most 100 unless -o FILE (--all for every row);
    /// --format ndjson streams every row, or any N
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,

    /// The configuration file's `limit`, which stands in for the built-in 25
    /// where no `--limit` was typed. Kept apart from `limit`, which holds
    /// only what was typed, so that a stream (ndjson) can tell a limit asked
    /// of it from the file's default for a page.
    #[arg(skip)]
    pub configured_limit: Option<Configured<usize>>,

    /// Leave out rows shallower than this
    #[arg(long, value_name = "N")]
    pub min_depth: Option<u32>,

    /// Leave out rows smaller than this (100M, 1.5G, 10KB, …)
    #[arg(long, value_parser = parse_size, value_name = "SIZE")]
    pub min_size: Option<u64>,

    /// Leave out rows larger than this
    #[arg(long, value_parser = parse_size, value_name = "SIZE")]
    pub max_size: Option<u64>,

    /// Rows untouched for at least this long (h, d, w, y)
    #[arg(long, value_name = "AGE")]
    pub older_than: Option<String>,

    /// Rows touched within this long
    #[arg(long, value_name = "AGE")]
    pub newer_than: Option<String>,

    /// Rows touched since this date: YYYY-MM-DD (local midnight), or RFC 3339 with its offset
    #[arg(long, value_name = "DATE")]
    pub since: Option<String>,

    /// Rows touched before this date, in either of --since's forms
    #[arg(long, value_name = "DATE")]
    pub until: Option<String>,

    /// The time the age flags measure
    #[arg(long, value_enum, default_value_t = TimeField::Mtime, value_name = "TIME")]
    pub time: TimeField,

    /// Rows of these kinds, of those the verb lists: file, dir, symlink, other
    #[arg(long = "type", value_enum, value_delimiter = ',', value_name = "KINDS")]
    pub kinds: Vec<KindArg>,

    /// The sort key
    #[arg(long, value_enum, value_name = "KEY")]
    pub sort: Option<SortKey>,

    /// Reverse the sort
    #[arg(short = 'r', long)]
    pub reverse: bool,

    /// Rows whose path matches this glob
    #[arg(long, value_name = "GLOB")]
    pub glob: Vec<String>,

    /// Rows whose path matches this regular expression
    #[arg(long, value_name = "REGEX")]
    pub regex: Option<String>,

    /// Show the rows --glob and --regex leave out instead
    #[arg(long)]
    pub invert: bool,

    /// Leave out rows whose path matches this glob
    #[arg(long, value_name = "GLOB")]
    pub exclude: Vec<String>,

    /// Every row, with no --limit: as ndjson, unless --plain or --format
    #[arg(long, conflicts_with = "limit")]
    pub all: bool,

    /// Treat a partial read, a directory or an entry it could not read, as a failure (exit 4)
    #[arg(long)]
    pub strict: bool,
}

/// `scan`'s flags.
#[derive(Debug, Clone, Args)]
pub struct ScanArgs {
    #[command(flatten)]
    pub walk: WalkArgs,

    /// Leave out paths matching this glob (a directory is listed, not entered)
    ///
    /// Matched below the root, case-sensitively; a leading / or ./ anchors it there
    ///
    /// A trailing / leaves out directories only (a symbolic link is not one)
    ///
    /// docs/rules.md in the source distribution gives the syntax
    #[arg(long, value_name = "GLOB", help_heading = "Scan")]
    pub exclude: Vec<String>,

    /// How deep the treemap is drawn (the scan reads the whole tree)
    #[arg(
        long,
        visible_alias = "max-depth",
        value_name = "N",
        help_heading = "Output"
    )]
    pub depth: Option<u32>,

    /// When to draw the treemap
    #[arg(long, value_enum, value_name = "WHEN", help_heading = "Output")]
    pub treemap: Option<TreemapWhen>,

    /// What colours the treemap's tiles
    ///
    /// lscolors takes LS_COLORS' *suffix= and ex= (with --attrs full) entries
    #[arg(long, value_enum, value_name = "BY", help_heading = "Output")]
    pub color_by: Option<ColorBy>,

    /// The colours: a theme name or the path of a theme file
    ///
    /// mocha|tokyo-night|dracula|gruvbox|light|terminal-native|no-color; by default
    /// DUSCOPE_THEME
    #[arg(
        long,
        value_name = "THEME",
        value_parser = ThemeName,
        hide_possible_values = true,
        help_heading = "Output"
    )]
    pub theme: Option<Theme>,

    /// Pool files into their directory's tile
    #[arg(long, help_heading = "Output")]
    pub pool_files: bool,

    /// The smallest tile the treemap draws, in half-cell units
    #[arg(long, value_enum, value_name = "UNITS", help_heading = "Output")]
    pub min_tile: Option<MinTile>,

    /// Save the scan as an index and print its id
    #[arg(long, help_heading = "Output")]
    pub save: bool,

    /// Print a saved scan of PATH younger than AGE instead of scanning (h, d, w, y)
    ///
    /// One taken with the same options, its files of patterns unchanged; nothing new is
    /// saved. Not with the treemap
    #[arg(
        long,
        value_name = "AGE",
        conflicts_with = "interactive",
        help_heading = "Output"
    )]
    pub reuse: Option<String>,

    /// Open the interactive viewer on the result
    #[arg(short = 'i', long, help_heading = "Output")]
    pub interactive: bool,
}

/// `view`'s arguments: the tree as the list verbs find it (a saved scan
/// that holds the path, or a scan run for the viewer), and the map's
/// colours.
#[derive(Debug, Clone, Args)]
pub struct ViewArgs {
    #[command(flatten)]
    pub walk: WalkArgs,

    #[command(flatten)]
    pub index: IndexArgs,

    /// What colours the treemap's tiles
    ///
    /// lscolors takes LS_COLORS' *suffix= and ex= (with --attrs full) entries
    #[arg(long, value_enum, value_name = "BY", help_heading = "Viewer")]
    pub color_by: Option<ColorBy>,

    /// The colours: a theme name or the path of a theme file
    ///
    /// mocha|tokyo-night|dracula|gruvbox|light|terminal-native|no-color; by
    /// default DUSCOPE_THEME, else the terminal's background picks light or mocha
    #[arg(
        long,
        value_name = "THEME",
        value_parser = ThemeName,
        hide_possible_values = true,
        help_heading = "Viewer"
    )]
    pub theme: Option<Theme>,
}

/// `top`'s flags.
#[derive(Debug, Clone, Args)]
pub struct TopArgs {
    #[command(flatten)]
    pub walk: WalkArgs,
    #[command(flatten)]
    pub query: QueryArgs,
    #[command(flatten)]
    pub index: IndexArgs,

    /// How deep to list, from 1: 1 by default, every level with --files
    #[arg(long, value_parser = depth_from_1(), value_name = "N", help_heading = "Top")]
    pub depth: Option<u32>,

    /// List files instead of directories (--type file, symlink or other picks among them)
    #[arg(long, help_heading = "Top")]
    pub files: bool,

    /// Don't look through a directory that holds 80% of its parent
    #[arg(long, help_heading = "Top")]
    pub no_cut_through: bool,

    /// Where the next page starts: an envelope's next_cursor
    #[arg(
        long,
        value_name = "CURSOR",
        conflicts_with = "all",
        help_heading = "Top"
    )]
    pub cursor: Option<String>,
}

/// `tree`'s flags.
#[derive(Debug, Clone, Args)]
pub struct TreeArgs {
    #[command(flatten)]
    pub walk: WalkArgs,
    #[command(flatten)]
    pub query: QueryArgs,
    #[command(flatten)]
    pub index: IndexArgs,

    /// How deep to list, from 1: 2 by default
    #[arg(long, value_parser = depth_from_1(), value_name = "N", help_heading = "Tree")]
    pub depth: Option<u32>,

    /// Leave out rows below this share of their parent, in percent from 0 to 100
    #[arg(
        long,
        value_parser = parse_pct,
        allow_negative_numbers = true,
        value_name = "PCT",
        help_heading = "Tree"
    )]
    pub min_pct: Option<f64>,
}

/// `by-type`'s flags.
#[derive(Debug, Clone, Args)]
pub struct ByTypeArgs {
    #[command(flatten)]
    pub walk: WalkArgs,
    #[command(flatten)]
    pub query: QueryArgs,
    #[command(flatten)]
    pub index: IndexArgs,

    /// Leave out files deeper than this, from 1
    #[arg(long, value_parser = depth_from_1(), value_name = "N", help_heading = "By type")]
    pub max_depth: Option<u32>,

    /// A classes table merged over the built-in one
    #[arg(long, value_name = "FILE", help_heading = "By type")]
    pub classes: Option<PathBuf>,

    /// Largest examples per class
    #[arg(long, value_name = "N", help_heading = "By type")]
    pub examples: Option<usize>,
}

/// `stale`'s flags.
#[derive(Debug, Clone, Args)]
pub struct StaleArgs {
    #[command(flatten)]
    pub walk: WalkArgs,
    #[command(flatten)]
    pub query: QueryArgs,
    #[command(flatten)]
    pub index: IndexArgs,

    /// Leave out files deeper than this, from 1
    #[arg(long, value_parser = depth_from_1(), value_name = "N", help_heading = "Stale")]
    pub max_depth: Option<u32>,

    /// Also require the access time to be older (implies --attrs full)
    #[arg(long, help_heading = "Stale")]
    pub atime: bool,

    /// Where the next page starts: an envelope's next_cursor
    #[arg(
        long,
        value_name = "CURSOR",
        conflicts_with = "all",
        help_heading = "Stale"
    )]
    pub cursor: Option<String>,
}

/// `caches`' flags.
#[derive(Debug, Clone, Args)]
pub struct CachesArgs {
    #[command(flatten)]
    pub walk: WalkArgs,
    #[command(flatten)]
    pub query: QueryArgs,
    #[command(flatten)]
    pub index: IndexArgs,

    /// Leave out caches deeper than this, from 1
    #[arg(long, value_parser = depth_from_1(), value_name = "N", help_heading = "Caches")]
    pub max_depth: Option<u32>,

    /// One row per project: the directory holding the caches' marker
    #[arg(long, help_heading = "Caches")]
    pub by_project: bool,

    /// Also list a cache's name without the marker that confirms it
    #[arg(long, help_heading = "Caches")]
    pub loose: bool,

    /// Where the next page starts: an envelope's next_cursor (not with --by-project)
    #[arg(
        long,
        value_name = "CURSOR",
        conflicts_with = "all",
        help_heading = "Caches"
    )]
    pub cursor: Option<String>,
}

/// `diff`'s arguments.
#[derive(Debug, Clone, Args)]
pub struct DiffArgs {
    /// The older saved scan: an id prefix, latest, or an index file
    #[arg(value_name = "OLD")]
    pub old: String,

    /// The newer saved scan
    #[arg(value_name = "NEW")]
    pub new: String,

    /// Compare this path, which both scans hold, rather than their roots
    #[arg(long, value_name = "PATH")]
    pub under: Option<PathBuf>,

    /// Read this index file although it is outside the index directory (repeatable)
    ///
    /// Outside the index directory, only the files --trust names are read
    #[arg(long, value_name = "FILE")]
    pub trust: Vec<PathBuf>,

    /// Leave out growth or shrinkage smaller than this (default 1M)
    #[arg(long, value_parser = parse_size, value_name = "SIZE")]
    pub min_delta: Option<u64>,

    /// Compare directories at this depth whole (alias: --max-depth)
    #[arg(long, visible_alias = "max-depth", value_name = "N")]
    pub depth: Option<u32>,

    /// Rows to show: 25 by default, at most 100 unless -o FILE (--all for every row);
    /// --format ndjson streams every row, or any N
    ///
    /// diff does not page: past the limit, --all or -o FILE gives the rest
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,

    /// The configuration file's `limit`, kept apart from `limit` as the
    /// list verbs keep it ([`QueryArgs::configured_limit`]).
    #[arg(skip)]
    pub configured_limit: Option<Configured<usize>>,

    /// Every row, with no --limit: as ndjson, unless --plain or --format
    #[arg(long, conflicts_with = "limit")]
    pub all: bool,

    /// The size compared: bytes on disk or apparent length
    #[arg(long, value_enum, value_name = "KIND")]
    pub size: Option<SizeKind>,
}

/// `export`'s flags; the format is `--format`.
#[derive(Debug, Clone, Args)]
pub struct ExportArgs {
    #[command(flatten)]
    pub walk: WalkArgs,
    #[command(flatten)]
    pub index: IndexArgs,
}

/// `render`'s flags; the format is `--format svg` or `png`, or the `-o`
/// file's.
#[derive(Debug, Clone, Args)]
pub struct RenderArgs {
    #[command(flatten)]
    pub walk: WalkArgs,

    #[command(flatten)]
    pub index: IndexArgs,

    /// How the tiles are laid out: squarified, or GrandPerspective's bisection
    #[arg(long, value_enum, value_name = "LAYOUT", help_heading = "Render")]
    pub layout: Option<Layout>,

    /// What colours the tiles
    ///
    /// lscolors takes LS_COLORS' *suffix= and ex= (with --attrs full) entries
    #[arg(long, value_enum, value_name = "BY", help_heading = "Render")]
    pub color_by: Option<ColorBy>,

    /// The colours: a theme name or the path of a theme file
    ///
    /// mocha|tokyo-night|dracula|gruvbox|light, or a theme file; by default
    /// the first of DUSCOPE_THEME and the configuration file's theme that has
    /// colours of its own, else mocha
    #[arg(
        long,
        value_name = "THEME",
        value_parser = ThemeName,
        hide_possible_values = true,
        help_heading = "Render"
    )]
    pub theme: Option<Theme>,

    /// How deep the map opens folders (the scan reads the whole tree)
    #[arg(
        long,
        visible_alias = "max-depth",
        value_name = "N",
        help_heading = "Render"
    )]
    pub depth: Option<u32>,

    /// Pool files into their directory's tile
    #[arg(long, help_heading = "Render")]
    pub pool_files: bool,

    /// The picture's width in pixels, 16 to 16384 (default 1200)
    #[arg(long, value_name = "PX", value_parser = clap::value_parser!(u16).range(16..=16_384), help_heading = "Render")]
    pub width: Option<u16>,

    /// The picture's height in pixels, 16 to 16384 (default 800)
    #[arg(long, value_name = "PX", value_parser = clap::value_parser!(u16).range(16..=16_384), help_heading = "Render")]
    pub height: Option<u16>,

    /// The configuration file's `theme`, a default below `DUSCOPE_THEME`.
    #[arg(skip)]
    pub configured_theme: Option<Theme>,
}

/// `--layout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Layout {
    /// Squarified strips: near-square tiles that hold labels
    Squarify,
    /// GrandPerspective's bisection of a size-balanced tree
    Gp,
}

/// `import`'s flags; `--format` names the file's format.
#[derive(Debug, Clone, Args)]
pub struct ImportArgs {
    /// The file the other tool wrote, gzipped or not; - reads stdin
    #[arg(value_name = "FILE")]
    pub file: PathBuf,

    /// The file's format: `--format`, which `main` moves here from the
    /// output's flags, or else the file's own.
    #[arg(skip)]
    pub format: Option<FormatArg>,
}

/// `rescan`'s flags.
#[derive(Debug, Clone, Args)]
pub struct RescanArgs {
    /// A path the saved scan holds (default: the current directory)
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// The saved scan to scan again: latest, an id prefix, or an index file
    #[arg(long, value_name = "SCAN")]
    pub scan: Option<String>,

    /// Read this index file although it is outside the index directory (repeatable)
    ///
    /// Outside the index directory, only the files --trust names are read
    #[arg(long, value_name = "FILE")]
    pub trust: Vec<PathBuf>,

    /// Scan the whole tree again, not only what changed
    #[arg(long, conflicts_with = "incremental")]
    pub full: bool,

    /// Scan only what changed since the saved scan, or fail
    ///
    /// By default a rescan does so where it can, else scans the whole tree
    ///
    /// By default it also scans the whole tree where that is quicker than a replay
    ///
    /// It can on macOS, from the FSEvents history; on Linux it never can
    #[arg(long)]
    pub incremental: bool,

    /// How old the saved scan may be to scan what changed (h, d, w, y; default 7d)
    #[arg(long, value_name = "AGE")]
    pub max_age: Option<String>,
}

/// `schema`'s flags.
#[derive(Debug, Clone, Args)]
pub struct SchemaArgs {
    /// The path whose saved scan gives the rows (default: the current directory)
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// The saved scan to count the rows of: latest, an id prefix, or an index file
    #[arg(long, value_name = "SCAN")]
    pub scan: Option<String>,

    /// Read this index file although it is outside the index directory (repeatable)
    ///
    /// Outside the index directory, only the files --trust names are read
    #[arg(long, value_name = "FILE")]
    pub trust: Vec<PathBuf>,

    /// Print VERB's envelope as JSON Schema; with no VERB, list them
    #[arg(long, value_name = "VERB", num_args = 0..=1, default_missing_value = "")]
    pub envelope: Option<String>,
}

/// `query`'s flags.
#[derive(Debug, Clone, Args)]
pub struct SqlArgs {
    /// One SELECT over the scan's tables; without a LIMIT, 25 rows at most
    #[arg(long, value_name = "SQL")]
    pub sql: String,

    /// The most rows a LIMIT may return (default and ceiling 10000)
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=10_000), value_name = "N")]
    pub max_rows: Option<u64>,

    /// Stop the statement after this many seconds (default 5, at most 60)
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=60), value_name = "SECONDS")]
    pub timeout: Option<u64>,

    #[command(flatten)]
    pub walk: WalkArgs,
    #[command(flatten)]
    pub index: IndexArgs,
}

/// `summary`'s flags.
#[derive(Debug, Clone, Args)]
pub struct SummaryArgs {
    #[command(flatten)]
    pub walk: WalkArgs,
    #[command(flatten)]
    pub index: IndexArgs,
}

/// `--size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SizeKind {
    /// Bytes allocated on disk
    Allocated,
    /// Apparent length
    Apparent,
}

/// `--attrs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AttrsArg {
    /// Sizes, times, identity
    Basic,
    /// Basic plus atime, btime, mode, uid and gid
    Full,
}

/// `--time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TimeField {
    /// Modification time
    Mtime,
    /// Access time (needs --attrs full)
    Atime,
    /// Inode change time
    Ctime,
    /// Creation time (needs --attrs full)
    Btime,
}

/// `--type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum KindArg {
    /// Regular files
    File,
    /// Directories
    Dir,
    /// Symbolic links
    Symlink,
    /// Sockets, pipes and devices
    Other,
}

/// `--sort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SortKey {
    /// Size, largest first
    Size,
    /// Entry count
    Count,
    /// Modification time
    Mtime,
    /// Path, bytewise
    Path,
}

/// `--treemap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TreemapWhen {
    /// On a terminal
    Auto,
    /// Never
    Never,
    /// Always, 80x24 when not on a terminal
    Always,
    /// In pixels, where the terminal shows images
    Pixels,
}

/// `--min-tile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MinTile {
    /// One unit: every tile that rounds to a unit (the default)
    #[value(name = "1")]
    One,
    /// Two units
    #[value(name = "2")]
    Two,
    /// Four units: a calmer picture
    #[value(name = "4")]
    Four,
}

/// `agent`'s flags.
#[derive(Debug, Clone, Args)]
pub struct AgentArgs {
    /// Write the briefing as a skill that agents' clients load
    ///
    /// To .agents/skills/duscope/ and .claude/skills/duscope/ (see --dir)
    #[arg(long)]
    pub skill: bool,

    /// Where the skill's two folders go (default: the working directory)
    #[arg(long, value_name = "DIR", requires = "skill")]
    pub dir: Option<PathBuf>,

    /// Replace a skill that is there
    #[arg(long, requires = "skill")]
    pub force: bool,
}

/// `mcp`'s flags. `--index-dir` and `--max-chars`, which every verb takes,
/// apply to the tools' verbs; `-q`, `-v` and `--debug` set what the server
/// logs to stderr.
#[derive(Debug, Clone, Args)]
pub struct McpArgs {
    /// A directory the client may read; nothing outside the roots is seen (repeatable)
    #[arg(long, value_name = "DIR", required = true, num_args = 1.., action = ArgAction::Append)]
    pub roots: Vec<PathBuf>,

    /// Offer the tool that moves paths to the Trash
    #[arg(long)]
    pub allow_delete: bool,

    /// What goes to stderr: error, warn, info or debug (default warn)
    // Deprecated for -q, -v and --debug, which every verb takes: hidden, and
    // a warning when given, until the next minor release removes it.
    #[arg(long, hide = true, value_enum, value_name = "LEVEL")]
    pub log_level: Option<LogLevel>,
}

/// `mcp --log-level`, deprecated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LogLevel {
    /// Errors
    Error,
    /// Warnings and errors
    Warn,
    /// What the server does, warnings and errors
    Info,
    /// Every message read and written
    Debug,
}

impl LogLevel {
    /// The level's name, as a log filter reads it.
    pub fn name(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
        }
    }
}

/// `--color-by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorBy {
    /// File class
    Type,
    /// Top-level folder
    Folder,
    /// Depth
    Level,
    /// Age
    Age,
    /// LS_COLORS, else file class
    Lscolors,
}

/// `--provider`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProviderArg {
    /// The platform's own
    Native,
    /// readdir and fstatat
    Fallback,
}

/// Fills from the configuration file what no flag and no environment
/// variable set: flag > environment > file > built-in. [`apply_environment`]
/// read `DUSCOPE_THREADS` and `DUSCOPE_THEME` into their flags, so a flag
/// still unset here was given neither way; `matches` (the verb's, or the
/// top level's without one) tell a defaulted `--attrs` from a given one. The
/// format goes to [`OutputArgs::configured`], below `DUSCOPE_FORMAT` and the
/// agent variables, once every key has passed: an error in the file is
/// reported as the flags and the environment ask, whichever key it is in. A
/// value the flag would refuse is a usage error naming the file and line;
/// the limit and the theme, which a verb can refuse only where it uses them
/// (`--limit` past 100, a theme file), keep their place in the file for it.
pub fn apply_config(cli: &mut Cli, matches: &ArgMatches, config: &Config) -> Result<(), Failure> {
    let d = &config.defaults;
    let refused = |key: &str, line: usize, why: &str| refused(config, key, line, why);
    let mut configured_format = None;
    if let Some(format) = &d.format {
        let configured: FormatArg = choice(config, "format", format)?;
        if let Some(verbs) = configured.verbs() {
            return Err(refused(
                "format",
                format.line,
                &format!("that format is for {verbs} alone, named with --format"),
            ));
        }
        configured_format = Some(configured);
    }
    cli.output.quiet = cli.global.quiet;
    if cli.global.index_dir.is_none() {
        cli.global.index_dir = d.index_dir.as_ref().map(|dir| dir.value.clone());
    }
    if let Some(age) = &d.max_age {
        timegrammar::parse_age(&age.value).map_err(|e| refused("max_age", age.line, &e))?;
    }
    // Where the files the configuration names are in it, for an error
    // about one.
    let classes_extra_at = config.lines.classes_extra.map(|line| config.at(line));
    let caches_extra_at = config.lines.caches_extra.map(|line| config.at(line));
    // Asked only of a verb that has --attrs: clap panics on an unknown id.
    let attrs_defaulted = || matches.value_source("attrs") == Some(ValueSource::DefaultValue);
    let walk_defaults = |walk: &mut WalkArgs| -> Result<(), Failure> {
        if walk.threads.is_none()
            && let Some(threads) = &d.threads
        {
            let n = parse_threads(&threads.value.to_string())
                .map_err(|_| refused("threads", threads.line, &format!("at most {MAX_THREADS}")))?;
            walk.threads = Some(n);
        }
        if !walk.apparent_size {
            size_default(config, &mut walk.size)?;
        }
        if let Some(attrs) = &d.attrs
            && attrs_defaulted()
        {
            walk.attrs = choice(config, "attrs", attrs)?;
        }
        if !walk.clones && !walk.no_clones && d.clones.as_ref().is_some_and(|c| !c.value) {
            walk.no_clones = true;
        }
        walk.config_excludes.clone_from(&config.excludes);
        walk.config_excludes_at = config
            .lines
            .excludes
            .iter()
            .map(|&line| config.at(line))
            .collect();
        walk.classes_extra.clone_from(&config.classes_extra);
        walk.classes_extra_at.clone_from(&classes_extra_at);
        walk.caches_extra.clone_from(&config.caches_extra);
        walk.caches_extra_at.clone_from(&caches_extra_at);
        Ok(())
    };
    let max_age_default = |max_age: &mut Option<String>| {
        if max_age.is_none() {
            *max_age = d.max_age.as_ref().map(|age| age.value.clone());
        }
    };
    let index_defaults = |index: &mut IndexArgs| max_age_default(&mut index.max_age);
    let query_defaults = |query: &mut QueryArgs, index: &mut IndexArgs| {
        query.configured_limit = configured_limit(config);
        index_defaults(index);
    };
    let list_defaults = |walk: &mut WalkArgs,
                         query: &mut QueryArgs,
                         index: &mut IndexArgs|
     -> Result<(), Failure> {
        walk_defaults(walk)?;
        query_defaults(query, index);
        Ok(())
    };
    let scan_defaults = |scan: &mut ScanArgs| -> Result<(), Failure> {
        walk_defaults(&mut scan.walk)?;
        if scan.theme.is_none() {
            scan.theme = configured_theme(config);
        }
        if scan.color_by.is_none()
            && let Some(by) = &d.color_by
        {
            scan.color_by = Some(choice(config, "color_by", by)?);
        }
        Ok(())
    };
    match &mut cli.verb {
        None => scan_defaults(&mut cli.scan)?,
        Some(Verb::Scan(args)) => scan_defaults(args)?,
        Some(Verb::Top(a)) => list_defaults(&mut a.walk, &mut a.query, &mut a.index)?,
        Some(Verb::Tree(a)) => list_defaults(&mut a.walk, &mut a.query, &mut a.index)?,
        Some(Verb::ByType(a)) => {
            list_defaults(&mut a.walk, &mut a.query, &mut a.index)?;
            if a.classes.is_none() {
                a.classes.clone_from(&config.classes_extra);
            }
        }
        Some(Verb::Stale(a)) => {
            list_defaults(&mut a.walk, &mut a.query, &mut a.index)?;
            // --atime reads access times: a scan run for it collects them,
            // and a saved one without them is passed over. An --attrs basic
            // typed beside it is left for the verb to refuse.
            if a.atime && attrs_defaulted() {
                a.walk.attrs = AttrsArg::Full;
            }
        }
        Some(Verb::Caches(a)) => list_defaults(&mut a.walk, &mut a.query, &mut a.index)?,
        Some(
            Verb::Summary(SummaryArgs { walk, index })
            | Verb::Query(SqlArgs { walk, index, .. })
            | Verb::Export(ExportArgs { walk, index }),
        ) => {
            walk_defaults(walk)?;
            index_defaults(index);
            // QDirStat's file holds owners and modes: a scan run for it
            // collects them, and a saved one without them is passed over.
            if cli.output.format == Some(FormatArg::Qdirstat)
                && matches.value_source("attrs") != Some(ValueSource::CommandLine)
            {
                walk.attrs = AttrsArg::Full;
            }
        }
        Some(Verb::Render(args)) => {
            walk_defaults(&mut args.walk)?;
            index_defaults(&mut args.index);
            args.configured_theme = configured_theme(config);
            if args.color_by.is_none()
                && let Some(by) = &d.color_by
            {
                args.color_by = Some(choice(config, "color_by", by)?);
            }
        }
        Some(Verb::View(args)) => {
            walk_defaults(&mut args.walk)?;
            index_defaults(&mut args.index);
            if args.theme.is_none() {
                args.theme = configured_theme(config);
            }
            if args.color_by.is_none()
                && let Some(by) = &d.color_by
            {
                args.color_by = Some(choice(config, "color_by", by)?);
            }
        }
        Some(Verb::Diff(args)) => {
            size_default(config, &mut args.size)?;
            args.configured_limit = configured_limit(config);
        }
        Some(Verb::Explain(args)) => {
            max_age_default(&mut args.max_age);
            args.caches_extra.clone_from(&config.caches_extra);
            args.caches_extra_at.clone_from(&caches_extra_at);
        }
        Some(Verb::Clean(args)) => {
            max_age_default(&mut args.max_age);
            args.caches_extra.clone_from(&config.caches_extra);
            args.caches_extra_at.clone_from(&caches_extra_at);
        }
        // A rescan takes the saved scan's options, not the file's; how old
        // a saved scan may be is the file's.
        Some(Verb::Rescan(args)) => max_age_default(&mut args.max_age),
        // An import reads a file: no scan options apply.
        Some(
            Verb::Scans(_)
            | Verb::Import(_)
            | Verb::Schema(_)
            | Verb::Mcp(_)
            | Verb::Agent(_)
            | Verb::Man
            | Verb::Completions(_),
        ) => {}
    }
    cli.output.configured = configured_format;
    Ok(())
}

/// `[defaults] limit`, the default of `--limit` where the built-in 25 is
/// one: the verb checks it, against the format and `-o`, where it is used.
fn configured_limit(config: &Config) -> Option<Configured<usize>> {
    config.defaults.limit.as_ref().map(|set| {
        let value = usize::try_from(set.value).unwrap_or(usize::MAX);
        Configured::new(config, "limit", set.line, value)
    })
}

/// `[defaults] theme`, which the verb reads where it draws the map. A pack's
/// name stays a name; any other value is a theme file's path, relative to
/// the configuration file's directory, so a bare `mine.toml` is the file
/// beside config.toml, never one in the working directory. (The file's
/// reader has joined a path with a separator already; one without, it
/// cannot tell from a pack's name.)
fn configured_theme(config: &Config) -> Option<Theme> {
    let set = config.defaults.theme.as_ref()?;
    let bare = !set.value.contains('/') && Pack::named(&set.value).is_none();
    let name = match config.file.as_deref().and_then(Path::parent) {
        Some(dir) if bare => dir.join(&set.value).into_os_string(),
        _ => OsString::from(&set.value),
    };
    Some(Theme {
        name,
        from: Origin::File(format!("{}: [defaults] theme", config.at(set.line))),
    })
}

/// `[defaults] size` where no flag set `--size`.
fn size_default(config: &Config, size: &mut Option<SizeKind>) -> Result<(), Failure> {
    if size.is_none()
        && let Some(set) = &config.defaults.size
    {
        *size = Some(choice(config, "size", set)?);
    }
    Ok(())
}

/// A `[defaults]` value the flag would refuse: a usage error naming the file
/// and line.
fn refused(config: &Config, key: &str, line: usize, why: &str) -> Failure {
    Failure::new(
        Exit::Usage,
        "usage",
        format!("{}: [defaults] {key}: {why}", config.at(line)),
    )
    .hint(CONFIG_HINT)
}

/// The value of a flag of enumerated values that the `[defaults]` key
/// `setting` gives.
fn choice<T: ValueEnum>(
    config: &Config,
    key: &str,
    setting: &Setting<String>,
) -> Result<T, Failure> {
    T::from_str(&setting.value, false).map_err(|_| {
        let names: Vec<String> = T::value_variants()
            .iter()
            .filter_map(ValueEnum::to_possible_value)
            .map(|v| v.get_name().to_owned())
            .collect();
        let why = format!("{:?} is not one of {}", setting.value, names.join("|"));
        refused(config, key, setting.line, &why)
    })
}

/// The most worker threads a scan starts. More than this is a typing
/// mistake, not a faster scan.
pub const MAX_THREADS: usize = 1024;

/// A thread count (`--threads`, `DUSCOPE_THREADS`): a whole number up to
/// [`MAX_THREADS`]. Blank, like 0, leaves the choice to the platform. (An
/// exported but empty `DUSCOPE_THREADS` is unset, and the configuration
/// file's `threads` applies: [`apply_environment`].)
pub fn parse_threads(text: &str) -> Result<usize, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    match text.parse::<usize>() {
        Ok(n) if n <= MAX_THREADS => Ok(n),
        Ok(_) => Err(format!("at most {MAX_THREADS} threads")),
        Err(_) => Err("not a whole number of threads".to_owned()),
    }
}

/// `--config`'s value: a file, or `none`. An empty one names neither, and
/// is refused rather than read as unset, as an empty `DUSCOPE_CONFIG` is: a
/// flag typed with nothing after it is a mistake, such as a variable that
/// was meant to hold a path.
fn config_file(value: OsString) -> Result<OsString, &'static str> {
    if value.is_empty() {
        Err("no file has an empty name: name the file, or none")
    } else {
        Ok(value)
    }
}

/// The multipliers of size suffixes: `K/M/G/T` are powers of 1,024, `KB/MB/GB/TB`
/// of 1,000; a bare number is bytes.
const SIZE_SUFFIXES: [(&str, u64); 9] = [
    ("KB", 1_000),
    ("MB", 1_000_000),
    ("GB", 1_000_000_000),
    ("TB", 1_000_000_000_000),
    ("K", 1 << 10),
    ("M", 1 << 20),
    ("G", 1 << 30),
    ("T", 1 << 40),
    ("B", 1),
];

/// A depth the list verbs take (`--depth`, `--max-depth`): counted from 1,
/// the path's own entries, so that 0 is refused, as a usage error naming
/// the flag.
fn depth_from_1() -> clap::builder::RangedI64ValueParser<u32> {
    clap::value_parser!(u32).range(1..)
}

/// `tree --min-pct`: a share in percent, a finite number from 0 to 100.
fn parse_pct(text: &str) -> Result<f64, String> {
    match text.trim().parse::<f64>() {
        Ok(pct) if pct.is_finite() && (0.0..=100.0).contains(&pct) => Ok(pct),
        _ => Err("a share is a number of percent from 0 to 100".to_owned()),
    }
}

/// A size argument: a number with an optional suffix (`100M`, `1.5G`,
/// `10KB`).
pub fn parse_size(text: &str) -> Result<u64, String> {
    let upper = text.trim().to_ascii_uppercase();
    let (number, multiplier) = SIZE_SUFFIXES
        .iter()
        .find_map(|&(suffix, m)| upper.strip_suffix(suffix).map(|n| (n.to_owned(), m)))
        .unwrap_or((upper.clone(), 1));
    let bad = || {
        format!(
            "{text:?} is not a size: use a number with K, M, G or T (KB, MB, … for powers of 1,000)"
        )
    };
    // A size needs a digit: `.` and `.K` are none.
    if !number.chars().any(|c| c.is_ascii_digit())
        || !number.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return Err(bad());
    }
    match number.split_once('.') {
        None => number
            .parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(multiplier))
            .ok_or_else(bad),
        Some((whole, fraction)) => {
            // Exact decimal arithmetic: whole·m + fraction·m / 10^digits.
            let whole: u64 = if whole.is_empty() {
                0
            } else {
                whole.parse().map_err(|_| bad())?
            };
            let digits = u32::try_from(fraction.len()).map_err(|_| bad())?;
            let scale = 10u64.checked_pow(digits).ok_or_else(bad)?;
            let fraction: u64 = if fraction.is_empty() {
                0
            } else {
                fraction.parse().map_err(|_| bad())?
            };
            let part = u128::from(fraction) * u128::from(multiplier) / u128::from(scale);
            whole
                .checked_mul(multiplier)
                .and_then(|w| w.checked_add(u64::try_from(part).ok()?))
                .ok_or_else(bad)
        }
    }
}

/// `--theme`: a pack's name or a theme file's path, taken as given; the
/// pack names are offered to the shell completions.
#[derive(Debug, Clone, Copy)]
struct ThemeName;

impl clap::builder::TypedValueParser for ThemeName {
    type Value = Theme;

    fn parse_ref(
        &self,
        _command: &clap::Command,
        _arg: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<Theme, clap::Error> {
        Ok(Theme {
            name: value.to_owned(),
            from: Origin::Flag,
        })
    }

    fn possible_values(
        &self,
    ) -> Option<Box<dyn Iterator<Item = clap::builder::PossibleValue> + '_>> {
        Some(Box::new(
            duscope_treemap::packs::NAMES
                .iter()
                .map(clap::builder::PossibleValue::new),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_THREADS, parse_threads};

    #[test]
    fn p1_cli_01_thread_counts_are_bounded() {
        assert_eq!(parse_threads(""), Ok(0));
        assert_eq!(parse_threads("  "), Ok(0));
        assert_eq!(parse_threads("0"), Ok(0));
        assert_eq!(parse_threads("8"), Ok(8));
        assert_eq!(parse_threads("1024"), Ok(MAX_THREADS));
        assert!(parse_threads("1025").is_err());
        assert!(parse_threads("-1").is_err());
        assert!(parse_threads("eight").is_err());
    }
}
