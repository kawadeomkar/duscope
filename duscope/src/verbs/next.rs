//! The envelope's `next`: up to three runnable commands for the same scan,
//! most useful first. Each names the scan so that it reads the scan the
//! envelope came from however many are saved after: by its id, with
//! `--index-dir` where a command without it would look elsewhere, or by
//! its index file outside an index directory. Each asks for `--json`, as
//! the envelope it rides in was. A scan that is not saved has no name, and
//! no hints. Where rows remain, the next page comes first: the command
//! that ran, on the absolute path, with `--cursor`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use clap::parser::ValueSource;
use clap::{ArgAction, CommandFactory};
use duscope_core::envelope::{
    ByTypeEntry, CacheEntry, Envelope, ProjectEntry, StaleEntry, TopEntry, TreeEntry,
};

use super::treemap::shell_quote;
use crate::cli::Cli;

/// The most hints an envelope carries.
const MAX: usize = 3;

/// A row a hint can point at.
pub trait Hinted {
    /// The path worth `explain`ing, if the row names one.
    fn hint_path(&self) -> Option<&str>;

    /// Whether the rows are `caches --by-project`'s.
    fn by_project() -> bool {
        false
    }
}

impl Hinted for TopEntry {
    fn hint_path(&self) -> Option<&str> {
        Some(&self.path)
    }
}

impl Hinted for TreeEntry {
    fn hint_path(&self) -> Option<&str> {
        // The root is the path the tree was asked about.
        (self.depth > 0).then_some(self.path.as_str())
    }
}

impl Hinted for ByTypeEntry {
    fn hint_path(&self) -> Option<&str> {
        self.largest.first().map(|example| example.path.as_str())
    }
}

impl Hinted for StaleEntry {
    fn hint_path(&self) -> Option<&str> {
        Some(&self.path)
    }
}

impl Hinted for CacheEntry {
    fn hint_path(&self) -> Option<&str> {
        Some(&self.path)
    }
}

impl Hinted for ProjectEntry {
    fn hint_path(&self) -> Option<&str> {
        self.project_root.as_deref()
    }

    fn by_project() -> bool {
        true
    }
}

/// The hints being gathered for a scan.
#[derive(Debug)]
pub struct Hints {
    /// The flags that name the scan.
    scan: Vec<String>,
    hints: Vec<String>,
}

impl Hints {
    /// Hints for the saved scan `id`, whose index is `file`; `None` for a
    /// scan not saved.
    pub fn new(id: Option<&str>, file: Option<&Path>) -> Option<Hints> {
        Some(Hints {
            scan: selector(id?, file?),
            hints: Vec::new(),
        })
    }

    /// The next page, when `cursor` says rows remain: the command that
    /// ran ([`rerun`]) with `path`, absolute, this scan, and `cursor`. A
    /// command line or a path that is not UTF-8 gets no hint.
    pub fn page(&mut self, cursor: Option<&str>, path: &str) -> &mut Hints {
        self.page_of(&crate::command_line(), cursor, path)
    }

    /// [`Hints::page`] of the command line `ran`, `duscope` first.
    fn page_of(&mut self, ran: &[OsString], cursor: Option<&str>, path: &str) -> &mut Hints {
        let Some(cursor) = cursor else {
            return self;
        };
        // A path that is not UTF-8 (read lossily) names no file.
        if path.contains('\u{fffd}') {
            return self;
        }
        let Some(mut args) = rerun(ran, path) else {
            return self;
        };
        args.extend(self.scan.iter().cloned());
        args.extend(["--cursor".to_owned(), cursor.to_owned()]);
        self.hints.push(line(args.iter().map(String::as_str)));
        self
    }

    /// `duscope <verb> <path> <flags> <the scan> --json`. A path that is
    /// not UTF-8 (read lossily) names no file, and gets no hint.
    pub fn run(&mut self, verb: &str, path: Option<&str>, flags: &[&str]) -> &mut Hints {
        let Some(path) = path.filter(|p| !p.contains('\u{fffd}')) else {
            return self;
        };
        let mut args = vec![verb, path];
        args.extend(flags);
        args.extend(self.scan.iter().map(String::as_str));
        args.push("--json");
        self.hints.push(line(args));
        self
    }

    /// `duscope explain --errors <the scan> --json`: `--errors` takes the
    /// scan `--scan` would.
    pub fn errors(&mut self) -> &mut Hints {
        let mut args = vec!["explain"];
        for arg in &self.scan {
            args.push(if arg == "--scan" { "--errors" } else { arg });
        }
        args.push("--json");
        self.hints.push(line(args));
        self
    }

    /// The hints, the first three.
    pub fn done(&mut self) -> Vec<String> {
        let mut hints = std::mem::take(&mut self.hints);
        hints.truncate(MAX);
        hints
    }
}

/// The flags a page's hint sets itself, by their ids, left out of the
/// command it repeats: the cursor and the scan's selector.
const SET_BY_HINT: [&str; 4] = ["cursor", "scan", "index_dir", "trust"];

/// The command line `ran` (`duscope` first) as clap reads it, to run
/// again after `duscope`: its verb, `path` in its path's place, and each
/// flag it gave, written long (`--quiet`, `--limit 2`, `--glob=-x` for a
/// value that starts with a dash), once for each time it was given. The
/// parse, not the spelling, says what each argument is: a cluster
/// (`-qo FILE`) is two flags and a value, and a value that equals the path
/// stays the value. `-o`'s file is left out, since the hint would write over
/// it, and so are the flags the hint sets ([`SET_BY_HINT`]). `None` where
/// the command line is not UTF-8 or does not parse.
fn rerun(ran: &[OsString], path: &str) -> Option<Vec<String>> {
    let mut command = Cli::command();
    let matches = command.try_get_matches_from_mut(ran).ok()?;
    command.build();
    let (verb, command, matches) = match matches.subcommand() {
        Some((verb, sub)) => (Some(verb), command.find_subcommand(verb)?, sub),
        None => (None, &command, &matches),
    };
    let mut args: Vec<String> = verb.map(str::to_owned).into_iter().collect();
    args.push(path.to_owned());
    for arg in command.get_arguments() {
        let id = arg.get_id().as_str();
        if id == "path"
            || id == "output"
            || SET_BY_HINT.contains(&id)
            || matches.value_source(id) != Some(ValueSource::CommandLine)
        {
            continue;
        }
        let Some(long) = arg.get_long().map(|long| format!("--{long}")) else {
            // A positional argument but the path: its values, as given.
            for value in matches.get_raw(id)? {
                args.push(value.to_str()?.to_owned());
            }
            continue;
        };
        match arg.get_action() {
            ArgAction::SetTrue | ArgAction::SetFalse => args.push(long),
            ArgAction::Count => {
                args.extend(std::iter::repeat_n(
                    long,
                    usize::from(matches.get_count(id)),
                ));
            }
            _ => {
                for value in matches.get_raw(id)? {
                    let value = value.to_str()?;
                    if value.is_empty() || value.starts_with('-') {
                        args.push(format!("{long}={value}"));
                    } else {
                        args.extend([long.clone(), value.to_owned()]);
                    }
                }
            }
        }
    }
    Some(args)
}

/// `duscope <verb> [path] <flags> <the scan>` for a person to run: the
/// saved scan `id`, whose index is `file`, named as the envelope's hints
/// name it (`--scan <id>`, with `--index-dir` or `--trust` where a command
/// without them would not find it), without their `--json`. An error's or
/// a footer's hint names a scan this way. A path that is not UTF-8 is
/// written lossily.
pub fn command(verb: &str, path: Option<&str>, flags: &[&str], id: &str, file: &Path) -> String {
    let scan = selector(id, file);
    let mut args = vec![verb];
    args.extend(path);
    args.extend(flags);
    args.extend(scan.iter().map(String::as_str));
    line(args)
}

/// The flags that name scan `id` in `file`: `--scan <id>` for an index in
/// the directory a command reads without `--index-dir`, with
/// `--index-dir` for one in another, and `--trust <file> --scan <file>`
/// for a file outside the `scans/<id>.db` layout, which the command read
/// trusted or inside the index directory.
fn selector(id: &str, file: &Path) -> Vec<String> {
    let in_layout = file.file_name() == Some(OsStr::new(&format!("{id}.db")))
        && file.parent().and_then(Path::file_name) == Some(OsStr::new("scans"));
    let dir = file.parent().and_then(Path::parent).filter(|_| in_layout);
    match dir {
        Some(dir) if Some(dir) == plain_dir().as_deref() => {
            vec!["--scan".to_owned(), id.to_owned()]
        }
        Some(dir) => vec![
            "--index-dir".to_owned(),
            dir.to_string_lossy().into_owned(),
            "--scan".to_owned(),
            id.to_owned(),
        ],
        None => {
            let file = file.to_string_lossy().into_owned();
            vec![
                "--trust".to_owned(),
                file.clone(),
                "--scan".to_owned(),
                file,
            ]
        }
    }
}

/// The index directory a command without `--index-dir` reads:
/// `DUSCOPE_INDEX_DIR`, then the configuration's `index_dir`
/// ([`super::configured_index_dir`]), then the default. An exported but
/// empty `DUSCOPE_INDEX_DIR` names none, as for the command itself.
fn plain_dir() -> Option<PathBuf> {
    std::env::var_os("DUSCOPE_INDEX_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(super::configured_index_dir)
        .or_else(|| duscope_core::index::default_dir(|name| std::env::var_os(name)))
}

/// The hints of a list verb's envelope, by its verb: the scan is in
/// `file`.
pub fn list<T: Hinted>(e: &Envelope<T>, file: Option<&Path>) -> Vec<String> {
    let Some(mut hints) = Hints::new(e.scan.id.as_deref(), file) else {
        return Vec::new();
    };
    let path = Some(e.query.path.as_str());
    let first = e.entries.iter().find_map(Hinted::hint_path);
    hints.page(e.next_cursor.as_deref(), &e.query.path);
    match e.query.command {
        "scan" | "rescan" | "import" => {
            hints
                .run("top", path, &[])
                .run("by-type", path, &[])
                .run("caches", path, &[])
        }
        "top" | "stale" => hints.run("explain", first, &[]).run("by-type", path, &[]),
        "tree" => hints
            .run("explain", first, &[])
            .run("top", path, &["--files"]),
        "by-type" => hints
            .run("explain", first, &[])
            .run("top", path, &["--files"])
            .run("caches", path, &[]),
        "caches" if T::by_project() => hints.run("explain", first, &[]).run("caches", path, &[]),
        "caches" => hints
            .run("explain", first, &[])
            .run("caches", path, &["--by-project"]),
        _ => &mut hints,
    };
    hints.done()
}

/// `args` as one command line for a POSIX shell, after `duscope`.
fn line<'a>(args: impl IntoIterator<Item = &'a str>) -> String {
    let mut line = String::from("duscope");
    for arg in args {
        line.push(' ');
        line.push_str(&shell_quote(arg));
    }
    line
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::path::Path;

    use super::{Hints, command, line, selector};

    /// The next-page hint of the command line `ran` for the saved scan in
    /// another index directory, its path `/r/T`.
    fn page(ran: &[&str]) -> Vec<String> {
        let ran: Vec<OsString> = ran.iter().map(OsString::from).collect();
        page_os(&ran, "/r/T")
    }

    fn page_os(ran: &[OsString], path: &str) -> Vec<String> {
        let file = Path::new("/elsewhere/scans/3f9a0c1d2e3f.db");
        let mut hints = Hints::new(Some("3f9a0c1d2e3f"), Some(file)).unwrap();
        hints.page_of(ran, Some("CUR"), path).done()
    }

    /// What every hint below ends with: the scan, and the cursor.
    const TAIL: &str = "--index-dir /elsewhere --scan 3f9a0c1d2e3f --cursor CUR";

    #[test]
    fn p5_cli_09_the_page_hint_never_keeps_o_however_it_is_spelled() {
        for ran in [
            &[
                "duscope", "top", "T", "--limit", "2", "--json", "-qo", "out.json",
            ][..],
            &[
                "duscope",
                "top",
                "T",
                "--limit",
                "2",
                "--json",
                "-q",
                "-oout.json",
            ],
            &[
                "duscope",
                "top",
                "T",
                "--limit",
                "2",
                "--json",
                "-q",
                "--output=out.json",
            ],
            &[
                "duscope", "top", "T", "--limit", "2", "--json", "-q", "--output", "out.json",
            ],
            &[
                "duscope", "-q", "-o", "out.json", "top", "T", "--limit", "2", "--json",
            ],
            &["duscope", "top", "-qoout.json", "T", "--json", "--limit=2"],
        ] {
            assert_eq!(
                page(ran),
                [format!("duscope top /r/T --limit 2 --json --quiet {TAIL}")],
                "{ran:?}"
            );
        }
    }

    #[test]
    fn p5_cli_09_the_page_hint_reads_the_command_as_the_parser_did() {
        // A flag's value that equals the path stays the value; the path is
        // the absolute one, in the path's place.
        assert_eq!(
            page(&["duscope", "top", "--exclude", "T", "T", "--files"]),
            [format!("duscope top /r/T --exclude T --files {TAIL}")]
        );
        assert_eq!(
            page(&["duscope", "stale", "T", "--exclude", "T"]),
            [format!("duscope stale /r/T --exclude T {TAIL}")]
        );
        // The working directory's path where none was given; the flags the
        // hint sets itself are left out, however they were given.
        assert_eq!(
            page(&[
                "duscope",
                "caches",
                "--cursor",
                "OLD",
                "--scan=3f9a",
                "--index-dir",
                "/x",
                "--trust",
                "/y.db",
            ]),
            [format!("duscope caches /r/T {TAIL}")]
        );
        // A count once for each time, a value list a value at a time, and a
        // value that starts with a dash attached to its flag.
        assert_eq!(
            page(&[
                "duscope",
                "top",
                "-vv",
                "--type",
                "file,dir",
                "--glob=-x*",
                "T"
            ]),
            [format!(
                "duscope top /r/T --type file --type dir '--glob=-x*' --verbose --verbose {TAIL}"
            )]
        );
        // No cursor, no page; a command line or a path that is not UTF-8,
        // no hint.
        let file = Path::new("/elsewhere/scans/3f9a0c1d2e3f.db");
        let mut hints = Hints::new(Some("3f9a0c1d2e3f"), Some(file)).unwrap();
        let ran = [OsString::from("duscope"), OsString::from("top")];
        assert!(hints.page_of(&ran, None, "/r/T").done().is_empty());
        let odd = [
            OsString::from("duscope"),
            OsString::from("top"),
            OsString::from("--glob"),
            OsString::from_vec(vec![b'x', 0xff]),
        ];
        assert!(page_os(&odd, "/r/T").is_empty());
        assert!(page_os(&ran, "/r/\u{fffd}").is_empty());
    }

    #[test]
    fn p2_cli_01_a_hint_is_a_runnable_command_line() {
        assert_eq!(line(["top", "/a b"]), "duscope top '/a b'");
        let file = Path::new("/elsewhere/scans/3f9a0c1d2e3f.db");
        let mut hints = Hints::new(Some("3f9a0c1d2e3f"), Some(file)).unwrap();
        let got = hints
            .run("explain", Some("/r/x"), &[])
            .run("top", Some("/r"), &["--files"])
            .run("explain", Some("/r/\u{fffd}"), &[])
            .errors()
            .run("stale", Some("/r"), &[])
            .done();
        assert_eq!(
            got,
            [
                "duscope explain /r/x --index-dir /elsewhere --scan 3f9a0c1d2e3f --json",
                "duscope top /r --files --index-dir /elsewhere --scan 3f9a0c1d2e3f --json",
                "duscope explain --index-dir /elsewhere --errors 3f9a0c1d2e3f --json",
            ]
        );
        assert!(Hints::new(None, Some(file)).is_none());
        assert!(Hints::new(Some("3f9a0c1d2e3f"), None).is_none());
        // An index file outside the layout is named by its path, trusted.
        assert_eq!(
            selector("3f9a0c1d2e3f", Path::new("/tmp/copy.db")),
            ["--trust", "/tmp/copy.db", "--scan", "/tmp/copy.db"]
        );
    }

    #[test]
    fn p5_core_02_a_command_for_a_person_names_the_scan_as_the_hints_do() {
        let file = Path::new("/elsewhere/scans/3f9a0c1d2e3f.db");
        assert_eq!(
            command("rescan", None, &[], "3f9a0c1d2e3f", file),
            "duscope rescan --index-dir /elsewhere --scan 3f9a0c1d2e3f"
        );
        assert_eq!(
            command("top", Some("/a b"), &["--files"], "3f9a0c1d2e3f", file),
            "duscope top '/a b' --files --index-dir /elsewhere --scan 3f9a0c1d2e3f"
        );
        assert_eq!(
            command(
                "rescan",
                None,
                &[],
                "3f9a0c1d2e3f",
                Path::new("/tmp/copy.db")
            ),
            "duscope rescan --trust /tmp/copy.db --scan /tmp/copy.db"
        );
    }
}
