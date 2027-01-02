//! The `duscope` binary: the command line, the verbs, and the exit codes.

#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod agent;
mod cli;
mod log;
mod out;
mod panic;
mod verbs;

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::parser::ValueSource;
use clap::{ArgMatches, CommandFactory, FromArgMatches, ValueEnum};
use duscope_core::CoreError;
use duscope_core::config::{Config, ConfigSource};

use cli::{Cli, TreemapWhen, Verb};
use out::{Capture, Output, OutputArgs};
use verbs::{Exit, Failure};

/// The musl builds (the Linux archives and `.deb`s) allocate with mimalloc:
/// musl's allocator serialises the walk's workers. macOS keeps the system
/// allocator. P1-BENCH-03 measured both (bench/results/allocator.json).
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

thread_local! {
    /// The command line being run: the process's own, or, while a verb
    /// runs for an MCP tool, that verb's (the next-page hint repeats it).
    static COMMAND_LINE: RefCell<Vec<OsString>> = const { RefCell::new(Vec::new()) };
}

/// The command line being run, `duscope` first.
pub fn command_line() -> Vec<OsString> {
    COMMAND_LINE.with(|line| line.borrow().clone())
}

fn main() -> ExitCode {
    panic::install();
    let args: Vec<OsString> = std::env::args_os().collect();
    COMMAND_LINE.with(|line| line.replace(args.clone()));
    let (cli, matches) = match parse(args.iter().cloned()) {
        Ok(parsed) => parsed,
        Err(error) => return refused(&error, &args),
    };
    // First, before duscope opens anything of its own: -o's name of a
    // descriptor (/dev/fd/3) reaches only one the process was started with.
    if let Some(file) = &cli.output.output {
        out::hold_descriptor(file);
    }
    log::init(log::filter(cli.global.verbosity(), |name| {
        std::env::var(name).ok()
    }));
    // mcp's stdout carries the protocol alone: a failure to start goes to
    // stderr. A configuration file that cannot be read says to run mcp
    // again, as execute names every other verb.
    if let Some(Verb::Mcp(args)) = &cli.verb {
        verbs::set_running_verb(cli.verb.as_ref());
        let served = verbs::own_text(cli.verb.as_ref())
            .map_or(Ok(()), |does| verbs::refuse_output_flags(&cli.output, does))
            .and_then(|()| verbs::mcp::serve(args, &cli.global, &cli.output));
        return match served {
            Ok(()) => ExitCode::SUCCESS,
            Err(failure) => {
                out::to_stderr(&failure);
                ExitCode::from(failure.exit.code())
            }
        };
    }
    ExitCode::from(execute(cli, &matches, None))
}

/// Runs the command line `argv` (`duscope` first) in this process, as the
/// binary would run it, but with what it writes to stdout kept in a
/// buffer: the verb behind an MCP tool. Returns its exit code and what it
/// wrote.
pub fn run_captured(argv: Vec<OsString>) -> (u8, Vec<u8>) {
    let capture = Capture::default();
    let server = COMMAND_LINE.with(|line| line.replace(argv.clone()));
    let code = match parse(argv) {
        Ok((cli, matches)) => execute(cli, &matches, Some(&capture)),
        Err(error) => {
            let failure = usage_failure(&error);
            json_output(Some(Rc::clone(&capture))).failure(&failure);
            failure.exit.code()
        }
    };
    COMMAND_LINE.with(|line| line.replace(server));
    let written = capture.take();
    (code, written)
}

/// Runs the verb `cli` names, after the configuration file, and returns
/// the exit code. What would go to stdout goes to `capture` when there is
/// one.
fn execute(mut cli: Cli, matches: &ArgMatches, capture: Option<&Capture>) -> u8 {
    // scan draws a treemap on a terminal; the other verbs print tables.
    let treemap = match &cli.verb {
        None => Some(cli.scan.treemap.unwrap_or(TreemapWhen::Auto)),
        Some(Verb::Scan(args)) => Some(args.treemap.unwrap_or(TreemapWhen::Auto)),
        Some(_) => None,
    };
    // A configuration file that cannot be read says to run this verb again.
    verbs::set_running_verb(cli.verb.as_ref());
    let source = ConfigSource::locate(cli.global.config.as_deref(), |name| std::env::var_os(name));
    let configured = Config::load(&source)
        .map_err(|e| config_source_failure(&e, &source))
        .and_then(|config| {
            // The directory a command without --index-dir reads: a hint
            // naming a scan saved there leaves the flag out.
            verbs::set_configured_index_dir(
                config
                    .defaults
                    .index_dir
                    .as_ref()
                    .map(|dir| dir.value.clone()),
            );
            cli::apply_config(&mut cli, matches, &config)
        })
        .map_err(|failure| verbs::mcp::unquoted(failure, verbs::mcp::CONFIGURATION));
    if let Err(failure) = configured {
        // Reported as the flags ask: apply_config sets the file's format
        // only once every key has passed.
        report_configuration(&failure, &cli.output, treemap, capture);
        return failure.exit.code();
    }
    // import's --format names the file's format, not the output's.
    if let Some(Verb::Import(args)) = &mut cli.verb {
        args.format = cli.output.format.take();
    }
    // --all streams: ndjson, unless the flags name another format; the
    // JSON envelope holds a page, not every row.
    let all = cli.wants_all();
    let all_as_json = all && (cli.output.json || cli.output.format == Some(out::FormatArg::Json));
    if all && !cli.output.json && !cli.output.plain && cli.output.format.is_none() {
        cli.output.format = Some(out::FormatArg::Ndjson);
    }
    let mut output = match Output::decide(&cli.output, treemap) {
        Ok(output) => captured(output, capture),
        Err(failure) => {
            report_undecided(&failure, capture);
            return failure.exit.code();
        }
    };
    if let Some(failure) = format_refused(&cli) {
        output.failure(&failure);
        return failure.exit.code();
    }
    if all_as_json {
        let failure = Failure::new(
            Exit::Usage,
            "usage",
            "--all streams every row, which the JSON envelope does not hold",
        )
        .hint("Run the command with --all --format ndjson, or --json with --limit");
        output.failure(&failure);
        return failure.exit.code();
    }
    // The output flags without the file's format, for an error in the file
    // that a verb finds where it uses a value.
    let flags_alone = OutputArgs {
        configured: None,
        ..cli.output.clone()
    };
    // The index directory, resolved once: the verb reads and saves there,
    // and a spilled envelope goes beside the saved scans, where scans
    // --prune finds it.
    let index_dir = verbs::index_dir(cli.global.index_dir.take(), |name| std::env::var_os(name));
    output.spill_dir = index_dir.as_ref().map(|dir| dir.join("out"));
    match verbs::run(cli, index_dir.as_deref(), &output) {
        Ok(()) => Exit::Success.code(),
        // Ctrl-C is the user's own doing: one line on stderr, no envelope.
        // A verb run for an MCP tool call was stopped by the call's
        // cancellation or deadline, and writes its envelope as for any
        // other failure. A clean that Ctrl-C stopped between two items wrote
        // its plan, with what went: its failure, reported, says on stderr
        // below what was not reached.
        Err(failure)
            if failure.exit == Exit::Interrupted && capture.is_none() && !failure.reported =>
        {
            verbs::report_interrupt();
            failure.exit.code()
        }
        // A verb run for an MCP tool call wrote its envelope to the capture,
        // which nothing has read yet: a failed save, a save refused after
        // the output (a linked `scans`), or one the call's cancellation or
        // deadline stopped, replaces it with the error, so that the client
        // is not handed a scan id no saved scan has (P3-MCP-09). A stop
        // before anything was written finds the capture empty.
        Err(failure)
            if capture.is_some()
                && (failure.code == "index_write_failed"
                    || (failure.code == "untrusted_index" && failure.reported)
                    || (failure.exit == Exit::Interrupted && !failure.reported)) =>
        {
            if let Some(capture) = capture {
                capture.borrow_mut().clear();
            }
            output.failure(&failure);
            failure.exit.code()
        }
        // On the command line an answer written already stands (a scan's
        // output, whose save failed after it; clean's plan, which carries
        // its own error): the failure goes to stderr, never as a second
        // envelope. A save before any output (query --sql, export) fails
        // as anything else does.
        Err(failure) if failure.reported => {
            out::to_stderr(&failure);
            failure.exit.code()
        }
        // An error in the configuration file that the verb found where it
        // used a value (a limit, a theme, a pattern, a file it names) is
        // reported as one apply_config finds is.
        Err(failure) if failure.configured || failure.hint.as_deref() == Some(cli::CONFIG_HINT) => {
            report_configuration(&failure, &flags_alone, treemap, capture);
            failure.exit.code()
        }
        Err(failure) => {
            output.failure(&failure);
            failure.exit.code()
        }
    }
}

/// An error in the configuration file, reported as the flags and the
/// environment ask (`args` holds none of the file's format), whichever key
/// it is in: a file whose own `format` decided how its errors are reported
/// would answer a JSON reader in text or a person in JSON, by key.
fn report_configuration(
    failure: &Failure,
    args: &OutputArgs,
    treemap: Option<TreemapWhen>,
    capture: Option<&Capture>,
) {
    match Output::decide(args, treemap) {
        Ok(output) => captured(output, capture).failure(failure),
        Err(_) => report_undecided(failure, capture),
    }
}

/// `output`, writing to `capture` when there is one.
fn captured(mut output: Output, capture: Option<&Capture>) -> Output {
    output.capture = capture.map(Rc::clone);
    output
}

/// A failure before the output's format was decided: on stderr, or, for a
/// verb an MCP tool runs, which always asks for JSON, as the error envelope.
fn report_undecided(failure: &Failure, capture: Option<&Capture>) {
    match capture {
        Some(capture) => json_output(Some(Rc::clone(capture))).failure(failure),
        None => out::to_stderr(failure),
    }
}

/// A configuration file that cannot be used: one that cannot be read
/// answers as any file the command line names does
/// ([`verbs::named_file_failure`]), and one with a bad key or value is a
/// usage error.
pub(crate) fn config_failure(error: &CoreError) -> Failure {
    config_failure_of(error, verbs::Named::Configuration)
}

/// [`config_failure`] of the configuration `source` locates: its default
/// file, which nothing on the command line names, may be left unread with
/// `--config none`, as its hint then says.
pub(crate) fn config_source_failure(error: &CoreError, source: &ConfigSource) -> Failure {
    let named = match source {
        ConfigSource::Default(_) => verbs::Named::DefaultConfiguration,
        _ => verbs::Named::Configuration,
    };
    config_failure_of(error, named)
}

/// [`config_failure`], the file read named as `named` says.
fn config_failure_of(error: &CoreError, named: verbs::Named<'_>) -> Failure {
    match error {
        CoreError::ConfigRead { file, source } => {
            verbs::named_file_failure(named, Path::new(file), error.to_string(), source)
        }
        CoreError::Config { message, .. } if message == duscope_core::config::EMPTY_INDEX_DIR => {
            Failure::new(Exit::Usage, "usage", error.to_string())
                .hint("Remove index_dir from the configuration file, or give it a directory")
        }
        _ => Failure::new(Exit::Usage, "usage", error.to_string()).hint(cli::CONFIG_HINT),
    }
}

/// A `--format` the verb does not take: beside `--json` or `--plain`,
/// which name the output as it does (import's, which names its input, was
/// moved out already), or one only another verb takes.
fn format_refused(cli: &Cli) -> Option<Failure> {
    let format = cli.output.format?;
    if cli.output.json || cli.output.plain {
        let flag = if cli.output.json { "--json" } else { "--plain" };
        return Some(
            Failure::new(
                Exit::Usage,
                "usage",
                format!("the argument '--format <FORMAT>' cannot be used with '{flag}'"),
            )
            .hint("Run duscope --help for the verbs and their flags"),
        );
    }
    let verbs = format.verbs()?;
    let taken = matches!(
        (format, &cli.verb),
        (
            out::FormatArg::Ncdu
                | out::FormatArg::Gpscan
                | out::FormatArg::Qdirstat
                | out::FormatArg::Csv,
            Some(Verb::Export(_))
        ) | (
            out::FormatArg::Svg | out::FormatArg::Png,
            Some(Verb::Render(_))
        )
    );
    if taken {
        return None;
    }
    let name = format
        .to_possible_value()
        .map_or_else(String::new, |v| v.get_name().to_owned());
    let verb = verbs.split(' ').next().unwrap_or(verbs);
    Some(
        Failure::new(
            Exit::Usage,
            "usage",
            format!("--format {name} is for {verbs} alone"),
        )
        .hint(format!("Run duscope {verb} --format {name}")),
    )
}

/// The command line and the matches of its verb (the top level's without
/// one). Without a verb, `scan`'s flags and path come first; with one, only
/// the global flags may come before it.
fn parse(argv: impl IntoIterator<Item = OsString>) -> Result<(Cli, ArgMatches), clap::Error> {
    let mut command = Cli::command();
    let matches = command.try_get_matches_from_mut(argv)?;
    if let Some((verb, _)) = matches.subcommand() {
        let before = command
            .get_arguments()
            .filter(|arg| !arg.is_global_set())
            .find(|arg| {
                matches.value_source(arg.get_id().as_str()) == Some(ValueSource::CommandLine)
            });
        if let Some(arg) = before {
            let name = arg.get_long().map_or_else(
                || arg.get_id().to_string().to_uppercase(),
                |long| format!("--{long}"),
            );
            return Err(command.error(
                ErrorKind::ArgumentConflict,
                format!("{name} comes before the verb; write it after: duscope {verb} {name} …"),
            ));
        }
    }
    let mut cli = Cli::from_arg_matches(&matches)?;
    cli::apply_environment(&mut cli, |name| std::env::var_os(name))
        .map_err(|why| command.error(ErrorKind::InvalidValue, why))?;
    let verb = matches
        .subcommand()
        .map_or_else(|| matches.clone(), |(_, sub)| sub.clone());
    Ok((cli, verb))
}

/// A command line clap did not run: `--help` and `--version` (exit 0), or a
/// usage error (exit 2), which is the error envelope when JSON was asked
/// for and clap's own message otherwise, or under `mcp` ([`is_mcp`]), whose
/// stdout is the protocol's.
fn refused(error: &clap::Error, line: &[OsString]) -> ExitCode {
    let args: Vec<String> = line
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let shown = matches!(
        error.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
    let requested = Output::json_requested(&args).filter(|_| shown || !is_mcp(line));
    if !shown && requested.is_none() {
        // clap repeats the argument it refused. Built without its `color`
        // feature, it styles nothing and so strips nothing: whatever that
        // argument holds survives `render().to_string()` as it is, so each
        // line is written as every line on stderr is, by the rule people's
        // text is shown by (`out::stderr_line`), once.
        let text = error.render().to_string();
        text.trim_end().lines().for_each(out::stderr_line);
        return ExitCode::from(Exit::Usage.code());
    }
    let Some(format) = requested.filter(|_| !shown) else {
        error.exit();
    };
    let failure = usage_failure(error);
    let mut output = json_output(None);
    output.format = format;
    output.failure(&failure);
    ExitCode::from(failure.exit.code())
}

/// Whether `line`, which clap refused, is a command line of `mcp`: the verb
/// clap reaches when it reads on past what it refuses. At a flag no verb
/// takes, before any verb, it reaches none.
fn is_mcp(line: &[OsString]) -> bool {
    Cli::command()
        .ignore_errors(true)
        .try_get_matches_from(line)
        .is_ok_and(|matches| matches.subcommand_name() == Some("mcp"))
}

/// The usage error of a command line clap refused: its first line, and
/// for required arguments not given, their names, which clap lists below
/// it. A `--cursor` given to a verb that has none, since it does not page,
/// is `invalid_cursor`, as any cursor a verb cannot take is.
fn usage_failure(error: &clap::Error) -> Failure {
    if let Some(verb) = unpaged(error) {
        return Failure::new(
            Exit::Usage,
            "invalid_cursor",
            format!("{verb} does not page: --cursor pages top, stale and caches"),
        )
        .hint("Rerun the command without --cursor");
    }
    let rendered = error.render().to_string();
    let message = rendered
        .lines()
        .next()
        .unwrap_or_default()
        .trim_start_matches("error: ")
        .to_owned();
    let message = match (error.kind(), error.get(ContextKind::InvalidArg)) {
        (ErrorKind::MissingRequiredArgument, Some(ContextValue::Strings(missing)))
            if !missing.is_empty() =>
        {
            format!("{message} {}", missing.join(", "))
        }
        _ => message,
    };
    Failure::new(Exit::Usage, "usage", message)
        .hint("Run duscope --help for the verbs and their flags")
}

/// The verb of a command line clap refused for its `--cursor`, a flag only
/// the verbs that page have: `scan` for a command line without a verb.
fn unpaged(error: &clap::Error) -> Option<String> {
    if error.kind() != ErrorKind::UnknownArgument {
        return None;
    }
    match error.get(ContextKind::InvalidArg) {
        Some(ContextValue::String(arg)) if arg == "--cursor" || arg.starts_with("--cursor=") => {}
        _ => return None,
    }
    let Some(ContextValue::StyledStr(usage)) = error.get(ContextKind::Usage) else {
        return None;
    };
    let usage = usage.to_string();
    let verb = usage
        .split_whitespace()
        .skip_while(|word| *word != "duscope")
        .nth(1)
        .filter(|word| !word.starts_with(['[', '<']))
        .unwrap_or("scan");
    Some(verb.to_owned())
}

/// The output of a failure reported as the JSON envelope whatever the
/// flags: to stdout, or to `capture`.
fn json_output(capture: Option<Capture>) -> Output {
    Output {
        format: out::Format::Json,
        color: false,
        units: out::Units::default(),
        null: false,
        header: false,
        quiet: false,
        fields: None,
        file: None,
        max_chars: 0,
        spill_dir: None,
        capture,
    }
}

#[cfg(test)]
mod tests {
    use crate::verbs::Exit;

    #[test]
    fn p1_cli_01_the_exit_code_table() {
        let table = [
            (Exit::Success, 0),
            (Exit::Runtime, 1),
            (Exit::Usage, 2),
            (Exit::NotFound, 3),
            (Exit::Permission, 4),
            (Exit::Interrupted, 130),
        ];
        for (exit, code) in table {
            assert_eq!(exit.code(), code, "{exit:?}");
        }
    }

    #[test]
    fn p2_idx_03_a_saved_scan_that_cannot_be_read_exits_5() {
        assert_eq!(Exit::Index.code(), 5);
    }
}
