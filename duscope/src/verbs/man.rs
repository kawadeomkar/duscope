//! `man`: the manual page, in roff. `clap_mangen` writes the name,
//! synopsis, description and options from the clap tree, so a new flag
//! cannot miss the page; the sections `clap` knows nothing of (INTERACTIVE
//! VIEWER, CLEANING UP, SQL QUERIES, MCP SERVER, AGENTS, ENVIRONMENT, EXIT
//! STATUS, FILES, EXAMPLES, CAVEATS) are written by hand beside this file.
//! The tests hold the viewer's key list to its key map, the refusals
//! `CLEANING UP` lists to `clean`'s, the tools of MCP SERVER to the
//! server's, and the tables, functions and limits of SQL QUERIES to the
//! sandbox's. Hidden (test-only) flags are left out.
//!
//! Each flag is described once, under a section that names the verbs that
//! take it: the flags of the scan a verb runs under SCAN OPTIONS, the output
//! flags every verb takes under OUTPUT OPTIONS, the filters the list verbs
//! share under FILTER OPTIONS, then under VERBS each verb with its usage and
//! the flags no section naming it describes (`scan`'s treemap flags, `diff`'s
//! `--limit`).

use std::collections::HashSet;
use std::fmt::Write as _;

use clap::{Arg, Args, Command, CommandFactory};
use clap_mangen::Man;

use super::{Exit, Failure};
use crate::cli::{Cli, WalkArgs, visible_verbs};
use crate::out::emit_bytes;

/// The page's date, changed with its hand-written prose.
const DATE: &str = "2026-12-25";

/// Where the documents the page names are, beside the source distribution:
/// the repository's `docs/` at this release's tag.
const DOCS: &str = concat!(
    env!("CARGO_PKG_REPOSITORY"),
    "/tree/v",
    env!("CARGO_PKG_VERSION"),
    "/docs"
);

/// What OUTPUT OPTIONS says of the verbs that write text of their own
/// (`verbs::refuse_output_flags`).
const OUTPUT_LEAD: &str = "Every verb takes these, before or after its name; but agent, man, \
                           completions and mcp, which write text of their own, refuse \
                           --json, --plain, --format, -o, --fields, --detail, --header and -0, \
                           and all but mcp refuse --max-chars. agent --skill takes --json, \
                           and then writes its answer (written, the files it wrote) and its \
                           errors as JSON envelopes.";

/// The hand-written sections, in order.
const SECTIONS: [&str; 10] = [
    include_str!("man/viewer.roff"),
    include_str!("man/clean.roff"),
    include_str!("man/sql.roff"),
    include_str!("man/mcp.roff"),
    include_str!("man/agent.roff"),
    include_str!("man/environment.roff"),
    include_str!("man/exit-status.roff"),
    include_str!("man/files.roff"),
    include_str!("man/examples.roff"),
    include_str!("man/caveats.roff"),
];

/// The help heading of the filters the list verbs share.
const FILTERS: &str = "Filters";

/// Prints the page.
pub fn run() -> Result<(), Failure> {
    let page = page().map_err(|e| {
        Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot write the manual page: {e}"),
        )
    })?;
    emit_bytes(page.as_bytes())
}

/// The page.
pub fn page() -> std::io::Result<String> {
    let mut command = Cli::command();
    command.build();
    let man = Man::new(command.clone()).manual("duscope manual");
    let mut out = String::new();
    out += &roff(|w| man.render_title(w))?;
    out += &roff(|w| man.render_name_section(w))?;
    out += &roff(|w| man.render_synopsis_section(w))?;
    out += &roff(|w| man.render_description_section(w))?;
    let verbs: Vec<&Command> = visible_verbs(&command).collect();
    // The flags of the scan a verb runs, and the verbs that take all of
    // them as duscope does.
    let walk: HashSet<String> = WalkArgs::augment_args(Command::default())
        .get_arguments()
        .map(|a| a.get_id().to_string())
        .collect();
    let global: HashSet<String> = command
        .get_arguments()
        .filter(|a| a.is_global_set())
        .map(|a| a.get_id().to_string())
        .collect();
    let scan_flags: Vec<&Arg> = command
        .get_arguments()
        .filter(|a| walk.contains(a.get_id().as_str()))
        .collect();
    let scanners: Vec<&Command> = verbs
        .iter()
        .copied()
        .filter(|v| scan_flags.iter().all(|a| takes(v, a)))
        .collect();
    // duscope's own flags, a section per heading: SCAN OPTIONS, OUTPUT
    // OPTIONS. scan's own flags, which duscope takes without a verb, are
    // under duscope scan.
    let shared = Man::new(only(&command, |a| {
        let id = a.get_id().as_str();
        global.contains(id) || walk.contains(id) || matches!(id, "help" | "version")
    }));
    let names: Vec<String> = scanners.iter().map(|v| v.get_name().to_owned()).collect();
    let scan_lead = format!(
        "duscope and the verbs {} take these, for the scan they run. Without a verb, duscope \
         scans, and takes the flags of duscope scan too.",
        list(&names)
    );
    out += &headed(
        &roff(|w| shared.render_options_section(w))?,
        &[("SCAN", &scan_lead), ("OUTPUT", OUTPUT_LEAD)],
    );
    // The filters, once, from the first verb that takes them.
    let filterers: Vec<&Command> = verbs
        .iter()
        .copied()
        .filter(|v| v.get_arguments().any(is_filter))
        .collect();
    let filters: Vec<&Arg> = filterers
        .first()
        .map(|first| first.get_arguments().filter(|a| is_filter(a)).collect())
        .unwrap_or_default();
    if let Some(first) = filterers.first() {
        let names: Vec<String> = filterers.iter().map(|v| v.get_name().to_owned()).collect();
        let _ = writeln!(
            out,
            ".SH \"FILTER OPTIONS\"\nThe verbs {} take these filters.",
            escape(&list(&names))
        );
        let shown = Man::new(only(first, is_filter));
        out += &bare(&roff(|w| shown.render_options_section(w))?);
    }
    // Each verb: its summary, its usage and the flags no section that names
    // it describes.
    out += ".SH VERBS\n";
    for verb in verbs {
        let scans = scanners.iter().any(|v| v.get_name() == verb.get_name());
        let filtered = filterers.iter().any(|v| v.get_name() == verb.get_name());
        let name = format!("duscope {}", verb.get_name());
        let _ = writeln!(out, ".SS \"{name}\"");
        if let Some(about) = verb.get_about() {
            let _ = writeln!(out, "{}", escape(&about.to_string()));
        }
        let usage = verb.clone().bin_name(&name).render_usage().to_string();
        let usage = usage.trim_start_matches("Usage:").trim();
        let _ = writeln!(out, ".PP\n\\fB{}\\fR", escape(usage));
        let new = Man::new(only(verb, |a| {
            let id = a.get_id().as_str();
            let described = global.contains(id)
                || (scans && scan_flags.iter().any(|s| same(s, a)))
                || (filtered && filters.iter().any(|f| same(f, a)));
            !described && !matches!(id, "help" | "version")
        }));
        out += &bare(&roff(|w| new.render_options_section(w))?);
        if let Some(after) = verb.get_after_help() {
            let _ = writeln!(out, ".PP\n{}", escape(&after.to_string()));
        }
    }
    for section in SECTIONS {
        out += section;
    }
    let _ = writeln!(
        out,
        ".PP\nThe documents this page names are in the source distribution's\n.I docs\n\
         folder, and online as they were for this release, at its tag\n.UR {DOCS}\n\
         in the repository\n.UE ."
    );
    out += &roff(|w| man.render_version_section(w))?;
    Ok(tidy(&out))
}

/// Whether `a` and `b` are one flag: the same id and help.
fn same(a: &Arg, b: &Arg) -> bool {
    a.get_id() == b.get_id() && help_of(a) == help_of(b)
}

/// Whether `verb` takes `flag` as it is described above it.
fn takes(verb: &Command, flag: &Arg) -> bool {
    verb.get_arguments().any(|a| same(a, flag))
}

/// What a `clap_mangen` renderer writes.
fn roff(render: impl FnOnce(&mut Vec<u8>) -> std::io::Result<()>) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    render(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `command` with every flag but those `keep` takes hidden.
fn only(command: &Command, keep: impl Fn(&Arg) -> bool) -> Command {
    let hide: Vec<String> = command
        .get_arguments()
        .filter(|a| !keep(a))
        .map(|a| a.get_id().to_string())
        .collect();
    hide.iter().fold(command.clone(), |command, id| {
        command.mut_arg(id, |a| a.hide(true))
    })
}

fn is_filter(arg: &Arg) -> bool {
    arg.get_help_heading() == Some(FILTERS)
}

fn help_of(arg: &Arg) -> String {
    arg.get_help().map(ToString::to_string).unwrap_or_default()
}

/// The options roff of `duscope` itself, each heading `X` a section
/// `X OPTIONS`, which starts with `X`'s line in `leads`, where it has one.
fn headed(roff: &str, leads: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(roff.len());
    for line in roff.lines() {
        match line.strip_prefix(".SH ") {
            Some("OPTIONS") | None => out.push_str(line),
            Some(heading) => {
                let heading = heading.trim_matches('"');
                let _ = write!(out, ".SH \"{heading} OPTIONS\"");
                if let Some((_, lead)) = leads.iter().find(|(h, _)| *h == heading) {
                    let _ = write!(out, "\n{}", escape(lead));
                }
            }
        }
        out.push('\n');
    }
    out
}

/// The options roff of one part of the page, without its section
/// headings: the flags fall under the heading the page gives them.
fn bare(roff: &str) -> String {
    let mut out = String::with_capacity(roff.len());
    for line in roff.lines().filter(|line| !line.starts_with(".SH ")) {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// `a, b and c`.
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// `clap_mangen`'s roff, made clean under `mandoc -T lint`: the title in
/// capitals with the page's date, no line break beside a blank line, no
/// trailing whitespace, and text lines of at most [`WIDTH`] bytes ([`fold`]).
fn tidy(roff: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    let roff = roff.replace(".br\n\n.br\n", ".sp\n");
    let mut out = String::with_capacity(roff.len());
    let mut filled = true;
    let mut tag = false;
    for line in roff.lines() {
        if line.starts_with(".TH ") {
            let _ = writeln!(
                out,
                ".TH DUSCOPE 1 {DATE} \"duscope {version}\" \"duscope manual\""
            );
            continue;
        }
        let line = line.trim_end();
        match line {
            ".nf" | ".EX" => filled = false,
            ".fi" | ".EE" => filled = true,
            _ => {}
        }
        // A `.TP` entry's tag is its next line, which stays whole.
        if filled && !tag {
            out.push_str(&fold(line));
        } else {
            out.push_str(line);
        }
        tag = line == ".TP";
        out.push('\n');
    }
    out
}

/// The widest text line `mandoc -T lint` takes without a word.
const WIDTH: usize = 80;

/// A text line of filled roff over [`WIDTH`] bytes as lines of at most that,
/// broken at spaces, which roff joins again: a break only where no line
/// would start with a space, a request's `.` or `'`, and not after an
/// escape's backslash. A request, or a line with two spaces in a row, is
/// kept whole.
fn fold(line: &str) -> String {
    if line.len() <= WIDTH || line.starts_with(['.', '\'']) || line.contains("  ") {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len() + 8);
    let mut width = 0;
    for (n, word) in line.split(' ').enumerate() {
        if n > 0 {
            let breaks = width > 0
                && width + 1 + word.len() > WIDTH
                && !word.starts_with(['.', '\''])
                && !out.ends_with('\\');
            if breaks {
                out.push('\n');
                width = 0;
            } else {
                out.push(' ');
                width += 1;
            }
        }
        out.push_str(word);
        width += word.len();
    }
    out
}

/// `text` with the characters roff reads as requests made literal.
fn escape(text: &str) -> String {
    let text = text.replace('\\', "\\e").replace('-', "\\-");
    if text.starts_with('.') || text.starts_with('\'') {
        format!("\\&{text}")
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use clap::{Command, CommandFactory};
    use duscope_core::envelope::values;

    use super::page;
    use crate::cli::Cli;

    /// The lines of `page`'s section `.SH name`, and within it, given
    /// `sub`, those of its subsection `.SS sub`: up to the next heading of
    /// the same level or above.
    fn part<'p>(page: &'p str, name: &str, sub: Option<&str>) -> Vec<&'p str> {
        let quoted = |s: &str| {
            if s.contains(' ') {
                format!("\"{s}\"")
            } else {
                s.to_owned()
            }
        };
        let within = |lines: Vec<&'p str>, heading: String, level: &[&str]| -> Vec<&'p str> {
            lines
                .into_iter()
                .skip_while(|l| *l != heading)
                .skip(1)
                .take_while(|l| !level.iter().any(|m| l.starts_with(m)))
                .collect()
        };
        let lines = within(
            page.lines().collect(),
            format!(".SH {}", quoted(name)),
            &[".SH "],
        );
        match sub {
            Some(sub) => within(lines, format!(".SS {}", quoted(sub)), &[".SH ", ".SS "]),
            None => lines,
        }
    }

    /// The words of each `.TP` entry's tag in `lines` (the line after the
    /// `.TP`), its macro, roff's quotes and escapes and the commas between
    /// keys gone: `.BR q ", " Ctrl\-C` is `q`, `Ctrl-C`.
    fn tags(lines: &[&str]) -> Vec<Vec<String>> {
        lines
            .windows(2)
            .filter(|pair| pair[0] == ".TP")
            .map(|pair| {
                let tag = pair[1];
                let text = tag
                    .strip_prefix(".BR ")
                    .or_else(|| tag.strip_prefix(".B "))
                    .unwrap_or(tag);
                text.replace("\\-", "-")
                    .replace(['"', ','], " ")
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect()
            })
            .collect()
    }

    #[test]
    fn p4_doc_01_the_viewers_keys_in_the_page_are_its_key_map() {
        let text = page().unwrap();
        let listed = tags(&part(&text, "INTERACTIVE VIEWER", Some("Keys")));
        let viewer: Vec<Vec<String>> = duscope_tui::key_rows()
            .into_iter()
            .map(|row| row.names)
            .collect();
        assert_eq!(
            listed, viewer,
            "INTERACTIVE VIEWER's key list against the keys `?` lists, row by row"
        );
    }

    #[test]
    fn p4_doc_01_the_refusals_in_the_page_are_clean_s() {
        let text = page().unwrap();
        let mut listed: Vec<String> = tags(&part(&text, "CLEANING UP", Some("Refusals")))
            .into_iter()
            .flatten()
            .collect();
        listed.sort();
        let mut refusals = values::REFUSALS.map(str::to_owned).to_vec();
        refusals.sort();
        assert_eq!(listed, refusals, "CLEANING UP's refusals against clean's");
    }

    #[test]
    fn p3_doc_01_the_tools_in_the_page_are_the_server_s() {
        let text = page().unwrap();
        let mut listed: Vec<String> = tags(&part(&text, "MCP SERVER", Some("Tools")))
            .into_iter()
            .flatten()
            .collect();
        listed.sort();
        let mut shipped: Vec<String> = duscope_mcp::tools::shipped()
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect();
        shipped.sort();
        assert_eq!(
            listed, shipped,
            "MCP SERVER's tools against the tools the server ships"
        );
    }

    #[test]
    fn p3_doc_01_the_skill_s_folders_in_the_page_are_the_ones_it_writes() {
        let text = page().unwrap();
        let skill = part(&text, "AGENTS", Some("The skill")).join("\n");
        for folder in crate::agent::SKILL_DIRS {
            assert!(
                skill.contains(&format!(".I {folder}/")),
                "AGENTS names {folder}/:\n{skill}"
            );
        }
    }

    #[test]
    fn p5_doc_01_the_sql_section_is_the_sandbox_s_tables_functions_and_limits() {
        use duscope_core::query::sql;
        let text = page().unwrap();
        let words = |lines: Vec<&str>| -> Vec<String> {
            lines
                .join(" ")
                .replace(['(', ')', ',', '"'], " ")
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        };
        let allowed = words(part(&text, "SQL QUERIES", Some("What a statement may do")));
        for table in sql::TABLES {
            assert!(
                allowed.iter().any(|w| w == table),
                "SQL QUERIES names the table {table}"
            );
        }
        // Each `.BI name( arg )` tag is one of duscope's functions, which
        // the sandbox allows.
        let mut functions: Vec<String> =
            part(&text, "SQL QUERIES", Some("Functions and parameters"))
                .iter()
                .filter_map(|l| l.strip_prefix(".BI "))
                .filter_map(|l| l.split_once('(').map(|(name, _)| name.to_owned()))
                .collect();
        functions.sort();
        assert_eq!(functions, ["human_size", "path", "under"]);
        assert!(
            functions
                .iter()
                .all(|f| sql::FUNCTIONS.contains(&f.as_str()))
        );
        let limits = part(&text, "SQL QUERIES", Some("Limits")).join(" ");
        for figure in [
            format!("{} rows at most", sql::DEFAULT_LIMIT),
            format!(
                "{},{:03} by default and at most",
                sql::MAX_ROWS / 1000,
                sql::MAX_ROWS % 1000
            ),
            format!("after {} seconds", sql::DEFAULT_TIMEOUT.as_secs()),
            format!("{} at most", sql::MAX_TIMEOUT.as_secs()),
        ] {
            assert!(
                limits.contains(&figure),
                "SQL QUERIES' limits say {figure:?}"
            );
        }
    }

    #[test]
    fn p4_doc_01_the_page_s_parts_and_tags_are_read_as_roff_writes_them() {
        let roff = ".SH NAME\nx\n.SH \"A B\"\ntext\n.SS Keys\n.TP\n.BR q \", \" Ctrl\\-C\n\
                    Quit.\n.TP\n.B /\nFilter.\n.SS Other\n.TP\n.B z\n.SH C\n";
        let keys = part(roff, "A B", Some("Keys"));
        assert_eq!(tags(&keys), [vec!["q", "Ctrl-C"], vec!["/"]]);
        assert_eq!(part(roff, "A B", None).len(), 11);
        assert!(part(roff, "A B", Some("Missing")).is_empty());
    }

    /// Every argument of `command` and its verbs, with whether it is hidden.
    fn args(command: &Command, out: &mut Vec<(String, bool)>) {
        for arg in command.get_arguments() {
            if let Some(long) = arg.get_long() {
                out.push((format!("--{long}"), arg.is_hide_set()));
            }
        }
        for verb in command.get_subcommands() {
            args(verb, out);
        }
    }

    #[test]
    fn p1_cli_04_every_visible_flag_is_in_the_page_and_no_hidden_one() {
        let text = page().unwrap();
        // roff writes a flag's dashes as \-.
        let shown = text.replace("\\-", "-");
        let mut all = Vec::new();
        let mut command = Cli::command();
        command.build();
        args(&command, &mut all);
        assert!(all.len() > 40, "{all:?}");
        for (flag, hidden) in &all {
            if *hidden {
                let shown_as = [
                    format!("{flag}\\fR"),
                    format!("{flag} "),
                    format!("{flag}="),
                ];
                assert!(
                    !shown_as.iter().any(|form| shown.contains(form.as_str())),
                    "{flag} is hidden but in the page"
                );
            } else if flag != "--help" && flag != "--version" {
                assert!(
                    shown.contains(flag.as_str()),
                    "{flag} is missing from the page"
                );
            }
        }
        // Each section once, in order; each verb a subsection of VERBS.
        let sections: Vec<&str> = text
            .lines()
            .filter_map(|l| l.strip_prefix(".SH "))
            .map(|s| s.trim_matches('"'))
            .collect();
        assert_eq!(
            sections,
            [
                "NAME",
                "SYNOPSIS",
                "DESCRIPTION",
                "OPTIONS",
                "SCAN OPTIONS",
                "OUTPUT OPTIONS",
                "FILTER OPTIONS",
                "VERBS",
                "INTERACTIVE VIEWER",
                "CLEANING UP",
                "SQL QUERIES",
                "MCP SERVER",
                "AGENTS",
                "ENVIRONMENT",
                "EXIT STATUS",
                "FILES",
                "EXAMPLES",
                "CAVEATS",
                "VERSION",
            ]
        );
        for verb in command.get_subcommands().filter(|v| !v.is_hide_set()) {
            let heading = format!(".SS \"duscope {}\"", verb.get_name());
            assert_eq!(
                text.contains(&heading),
                verb.get_name() != "help",
                "{heading}"
            );
        }
    }

    #[test]
    fn p5_cli_09_a_long_text_line_is_folded_where_roff_joins_it() {
        use super::{WIDTH, fold};
        let words = "word ".repeat(40);
        let folded = fold(words.trim_end());
        assert!(folded.lines().count() > 2, "{folded}");
        assert!(
            folded
                .lines()
                .all(|l| l.len() <= WIDTH && !l.starts_with(' '))
        );
        assert_eq!(folded.replace('\n', " "), words.trim_end());
        // No line starts as a request does, nor splits an escaped space.
        let text = format!("{} .TH x\\ y", "a".repeat(WIDTH - 3));
        let folded = fold(&text);
        assert!(folded.lines().all(|l| !l.starts_with('.')), "{folded}");
        assert!(!folded.contains("\\\n"), "{folded}");
        for kept in [".TP a long request", "two  spaces"] {
            let long = format!("{kept} {}", "b ".repeat(50));
            assert_eq!(fold(&long), long);
        }
        // The page's own text lines, all within the width.
        let text = page().unwrap();
        let long: Vec<&str> = text
            .lines()
            .filter(|l| l.len() > WIDTH && !l.starts_with('.'))
            .collect();
        assert!(long.is_empty(), "{long:#?}");
    }

    #[test]
    fn p5_cli_09_each_flag_is_listed_where_it_applies() {
        let text = page().unwrap();
        // Text as roff reads it: lines joined, dashes plain.
        let flags = |sub: Option<&str>, section: &str| -> String {
            part(&text, section, sub).join(" ").replace("\\-", "-")
        };
        let scan = flags(None, "SCAN OPTIONS");
        let output = flags(None, "OUTPUT OPTIONS");
        let of = |verb: &str| flags(Some(&format!("duscope {verb}")), "VERBS");
        // The scan flags every scanning verb takes, under SCAN OPTIONS, with
        // the verbs that take them; scan's own flags under scan.
        assert!(scan.contains("--threads"), "{scan}");
        assert!(
            scan.contains("duscope and the verbs scan, top, tree"),
            "{scan}"
        );
        for own in ["--save", "--reuse", "--treemap", "--interactive"] {
            assert!(!scan.contains(own), "{own} under SCAN OPTIONS");
            assert!(of("scan").contains(own), "{own} under scan");
        }
        assert!(!of("scan").contains("--threads"));
        // The flags of text of its own, refused where they are listed.
        assert!(
            output
                .contains("agent, man, completions and mcp, which write text of their own, refuse"),
            "{output}"
        );
        for verb in ["agent", "man", "completions"] {
            assert!(
                of(verb).contains("--json, --plain, --format, -o, --max-chars"),
                "{verb}"
            );
        }
        let mcp = of("mcp");
        assert!(
            mcp.contains("-q errors alone, -v what the server does, --debug"),
            "{mcp}"
        );
        assert!(!mcp.contains("--log-level"), "{mcp}");
        // The limits each verb holds, in its own entry.
        let diff = of("diff");
        assert!(
            diff.contains("25 by default, at most 100 unless -o FILE"),
            "{diff}"
        );
        assert!(diff.contains("diff does not page"), "{diff}");
        assert!(of("top").contains("--cursor"));
        assert!(!of("tree").contains("--cursor"));
        assert!(of("explain").contains("--extents"));
        assert!(
            output.contains("stays there until scans --prune"),
            "{output}"
        );
        assert!(
            output.contains("which removes those over a week old"),
            "{output}"
        );
        // The documents the page names, at this release's tag.
        let caveats = part(&text, "CAVEATS", None).join("\n");
        let url = format!(
            ".UR {}/tree/v{}/docs",
            env!("CARGO_PKG_REPOSITORY"),
            env!("CARGO_PKG_VERSION")
        );
        assert!(caveats.contains(&url), "{caveats}");
    }
}
