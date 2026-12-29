//! `explain`'s git facts: the nearest repository above a path, whether the
//! path is ignored there (and precious, git's `$`-prefixed ignore syntax),
//! and whether any tracked file lies at or under it.
//!
//! The ignore files are those git reads: the repository's `info/exclude`
//! (the common directory's, for a linked worktree), `core.excludesFile` from
//! the repository's or the user's configuration (else git's default,
//! `$XDG_CONFIG_HOME/git/ignore`), and each `.gitignore` from the
//! repository's root down to the path, compared without case when
//! `core.ignoreCase` is set. A directory git ignores hides everything under
//! it, as git does not look inside. The repository's index file is read
//! only when a repository is found, so a path outside one reads none.
//!
//! Each file is read through [`duscope_walk::read_regular`]: only a regular
//! file, and only up to a cap of its kind (64 KiB for a `.git` file and
//! `commondir`, 1 MiB per configuration file, 1 GiB for the index and a
//! shared index), and the ignore files of one lookup only up to 1 MiB
//! together, so a FIFO or a device in a repository cannot block `explain`
//! or fill its memory. Links are followed (a `~/.gitconfig` is often one),
//! except to an in-tree `.gitignore`, which git has not followed since
//! 2.32: a `.gitignore` that is a link reads as absent.
//!
//! An ignore file holding a pattern with more than
//! [`duscope_walk::STAR_STARS`] `**`, on a line longer than
//! [`duscope_walk::LINE_BYTES`], or with a `[:` that opens no class, fails
//! the lookup, as one past the budget does: each `**` may double what a
//! match costs, a class costs its length each time it is tried, and such a
//! `[:` sends wildmatch back over the rest of the pattern
//! ([`duscope_walk::refused_line`]). From a shell the failure names the line
//! and the cap; in a tool call it says the same of every such file,
//! whichever line and cap (`refused`, the one place either site takes its
//! reason from). The patterns are matched one at a time
//! ([`duscope_walk::deciding`]), and a stopped tool call
//! ([`live::cancelled`]) tries no more of them (P5-SEC-08).
//!
//! For an MCP tool call ([`crate::live::checked`]) every read, and each look
//! for `.git` above the path, goes through descriptors with no link in any
//! component: a link there, the file's own included, reads as absent, so a
//! directory swapped for a link while the call runs leads no read elsewhere.
//!
//! What a file names (`gitdir:`, `commondir`, `core.excludesFile`) is found
//! first ([`leads`]). A client may have written a repository's files within
//! the roots, so a tool call reads what they name only within them; a `.git`
//! or `commondir` outside the roots, which no client writes, leads where it
//! says, as from a shell. A repository's `core.excludesFile` is read only
//! within the roots, wherever its configuration lies. The user's own
//! configuration and excludes file are read wherever they lie, and one that
//! lies within the roots leads only within them. And a client may have had a
//! link to any file made, so no failure a reply gives holds text read from a
//! file, a path built from it included (`failed`).

use std::borrow::Cow;
use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::fmt::{Display, Write as _};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use duscope_walk::{RefusedLine, Stopped, deciding, refused_line};
use gix_ignore::glob::pattern::Case;
use gix_ignore::search::Ignore;

use crate::live::{self, leads, read_regular, within};

/// The most read of a `.git` file and of `commondir`, each a path.
const DOT_GIT_CAP: u64 = 64 << 10;

/// The most read of each configuration file.
const CONFIG_CAP: u64 = 1 << 20;

/// The most read of the ignore files of one lookup, together: the excludes
/// file, `info/exclude` and each `.gitignore` from the repository's root
/// down to the path. One budget for the lookup, not a cap for each file:
/// parsed, short patterns take over 40 times their text, and a path can
/// have a `.gitignore` at every level, so at 16 MiB a file a lookup three
/// levels deep took 2 GB of memory. At this budget it takes about 45 MB at
/// most. Real ignore files are far smaller: most are under a kilobyte, and
/// a long one, Homebrew's `.gitignore`, is 7 KB, so a megabyte is over a
/// hundred times what a path's ignore files hold together. Git's own bound,
/// which skips a pattern file of 100 MiB or more, guards against abuse; it
/// is not a size a repository needs.
const IGNORE_BUDGET: u64 = 1 << 20;

/// The most read of the repository's index and of a split index's shared
/// index.
const INDEX_CAP: u64 = 1 << 30;

/// `path` read whole as text, following links ([`read_regular`]), at most
/// `cap` bytes.
fn read_text(path: &Path, cap: u64) -> io::Result<String> {
    String::from_utf8(read_regular(path, cap, true)?).map_err(|e| {
        if live::is_checked() {
            // `e` says where in the text it is not UTF-8.
            io::ErrorKind::InvalidData.into()
        } else {
            io::Error::new(io::ErrorKind::InvalidData, e)
        }
    })
}

/// Why a lookup failed, `why` at `file`: what `explain` reports. From a shell
/// it names the file by its path. A tool call's reply does only where the
/// client could have named it: a `.git` or a `.gitignore` (`what` is `None`)
/// within the roots. Any other file is called `what` it is, since its path may
/// be built from a file's text, or lie outside the roots.
fn failed(file: &Path, what: Option<&str>, why: impl Display) -> String {
    let name = file.file_name().unwrap_or(file.as_os_str());
    match what {
        Some(what) if live::is_checked() => format!("{what}: {why}"),
        None if live::is_checked() && !within(file) => format!("{}: {why}", name.display()),
        _ => format!("{}: {why}", file.display()),
    }
}

/// Why an ignore file holding `line`, a pattern past the caps, fails a
/// lookup. From a shell, the line and the cap. In a tool call one text,
/// whichever file, line and cap: which line of an ignore file outside the
/// roots, or of one a client hard-linked into them from a file it cannot
/// read, holds such a pattern, and which cap it passes, would tell what that
/// file holds (P5-SEC-08).
fn refused(line: RefusedLine) -> String {
    if live::is_checked() {
        "it holds a pattern past the caps on gitignore patterns".to_owned()
    } else {
        line.to_string()
    }
}

/// Whether something is at `path`, a link followed (`Path::exists`); under
/// [`crate::live::checked`], through descriptors and not followed.
fn exists(path: &Path) -> bool {
    if live::is_checked() {
        matches!(live::kind(path), Ok(Some(_)))
    } else {
        path.exists()
    }
}

/// Whether `path` is a directory, a link followed (`Path::is_dir`); under
/// [`crate::live::checked`], through descriptors and not followed.
fn is_dir(path: &Path) -> bool {
    if live::is_checked() {
        matches!(live::kind(path), Ok(Some(duscope_walk::Kind::Dir)))
    } else {
        path.is_dir()
    }
}

/// The ignore file at `file`, read within what is `left` of its lookup's
/// [`IGNORE_BUDGET`], which loses what was read. A file longer than what is
/// left is refused by its length, unopened, as `FileTooLarge`.
fn read_ignore(file: &Path, left: &mut u64, follow: bool) -> io::Result<Vec<u8>> {
    let text = read_regular(file, *left, follow).map_err(|e| {
        if e.kind() == io::ErrorKind::FileTooLarge {
            io::Error::new(
                e.kind(),
                format!(
                    "with this file, the ignore files hold more than {IGNORE_BUDGET} bytes, \
                     the most read of them in one lookup"
                ),
            )
        } else {
            e
        }
    })?;
    *left = left.saturating_sub(u64::try_from(text.len()).unwrap_or(u64::MAX));
    Ok(text)
}

/// What git says of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFacts {
    /// The repository's working tree root.
    pub repo_root: PathBuf,
    /// Whether git ignores the path (or a directory above it).
    pub ignored: bool,
    /// Whether the ignoring pattern marks it precious (`$name`).
    pub precious: bool,
    /// Whether a tracked file lies at or under the path.
    pub tracked_inside: bool,
    /// Where the path lies below a sparse index's directory entry, which
    /// lists none of the files it stands for: how many of the path's
    /// components below the repository's root the entry spans (1 for `b/`).
    /// `tracked_inside` is false there.
    pub sparse_entry: Option<usize>,
}

thread_local! {
    /// Index files this thread has read, for the test that a path outside
    /// a repository reads none.
    static INDEX_READS: Cell<usize> = const { Cell::new(0) };
}

/// How many index files this thread has read.
pub fn index_reads() -> usize {
    INDEX_READS.get()
}

/// The nearest directory at or above `path` holding `.git` (a directory, or
/// a file naming one).
pub fn repo_root(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|dir| exists(&dir.join(".git")))
        .map(Path::to_owned)
}

/// The facts of `path` (absolute; a directory when `is_dir`), `None` when no
/// repository holds it. `env` reads a variable. A file git needs that cannot
/// be read is an error, which `explain` reports as low confidence.
pub fn facts(
    path: &Path,
    is_dir: bool,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<Option<GitFacts>, String> {
    let Some(root) = repo_root(path) else {
        return Ok(None);
    };
    let git_dir = git_dir(&root)?;
    // A linked worktree keeps its own index; the shared exclude file and
    // configuration are in the common directory.
    let common = match read_text(&git_dir.join("commondir"), DOT_GIT_CAP) {
        Ok(named) => named_dir(&git_dir, named.trim(), within(&git_dir))?,
        Err(_) => git_dir.clone(),
    };
    let config = Config::read(&common, &env);
    if let Some(refused) = config.refused {
        return Err(refused);
    }
    let rel: Vec<&[u8]> = path
        .strip_prefix(&root)
        .map_err(|e| e.to_string())?
        .components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.as_bytes()),
            _ => None,
        })
        .collect();
    // The names git compares: composed where the repository says git
    // composes them, else the names on the disk.
    let composed: Vec<Cow<'_, [u8]>> = rel
        .iter()
        .map(|name| {
            if config.precompose_unicode {
                precompose(name)
            } else {
                Cow::Borrowed(*name)
            }
        })
        .collect();
    let (ignored, precious) = ignored(&root, &common, &config, &rel, &composed, is_dir)?;
    let (tracked_inside, sparse_entry) = tracked_inside(&git_dir, &config, &composed)?;
    Ok(Some(GitFacts {
        repo_root: root,
        ignored,
        precious,
        tracked_inside,
        sparse_entry,
    }))
}

/// The repository's git directory: `.git`, or the directory a `.git` file
/// names (`gitdir: <path>`, as a worktree or submodule has).
fn git_dir(root: &Path) -> Result<PathBuf, String> {
    let dot_git = root.join(".git");
    if is_dir(&dot_git) {
        return Ok(dot_git);
    }
    let text = read_text(&dot_git, DOT_GIT_CAP).map_err(|e| failed(&dot_git, None, e))?;
    let named = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))
        .map(str::trim)
        .ok_or_else(|| failed(&dot_git, None, "no gitdir line"))?;
    named_dir(root, named, within(root))
}

/// The git directory `named`, which a `.git` file's `gitdir:` or a
/// `commondir` gives relative to `base`: `../.git/modules/sub`, a
/// submodule's, is `.git/modules/sub`. Where a tool call's client may have
/// written `named` (`theirs`: the file lies within the roots), the call has
/// none outside its roots, and is told so alike whether one is there. Where
/// anything lies outside the roots, every failure of such a text is told
/// with those words: one hard-linked from a file the client cannot read
/// would otherwise show by its kind of failure whether that file's text is
/// longer than a read descends.
fn named_dir(base: &Path, named: &str, theirs: bool) -> Result<PathBuf, String> {
    const ONE: &str = "its git directory is outside the server's roots, or is not there";
    leads(&base.join(named), theirs).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => ONE.to_owned(),
        _ if theirs && live::anything_outside() => ONE.to_owned(),
        _ => format!("its git directory: {e}"),
    })
}

/// What git's configuration says that these facts read: the ignore file
/// beside `info/exclude`, and whether a tool call's client may have written
/// what names it; whether names compare without case, and composed; and the
/// object format. `refused` is why the lookup fails where git refuses the
/// configuration, as it exits 128 for it.
#[derive(Debug, Default)]
// Independent settings, as git's configuration holds them.
#[allow(clippy::struct_excessive_bools)]
struct Config {
    excludes_file: Option<PathBuf>,
    excludes_theirs: bool,
    ignore_case: bool,
    precompose_unicode: bool,
    sha256: bool,
    refused: Option<String>,
}

/// The repository's configuration file, as a tool call's failure names it.
const REPOSITORY_CONFIG: &str = "the repository's configuration";

/// A configuration file of the user's, as a tool call's failure names it.
const USER_CONFIG: &str = "the user's configuration";

impl Config {
    /// The configuration git reads for these facts, as git reads it: the
    /// user's (`$XDG_CONFIG_HOME/git/config`, then `~/.gitconfig`), then the
    /// repository's (in its common directory), each value the last one read
    /// (so the repository's wins), and the object format from the
    /// repository's alone. The excludes file defaults to
    /// `$XDG_CONFIG_HOME/git/ignore`. A file that cannot be read adds
    /// nothing; one git cannot parse, or a value of these keys git refuses,
    /// sets `refused`, the one git stops at: a line of the user's files it
    /// cannot parse, which it parses first; then in the repository's file,
    /// read for its format, an object format it refuses or a line it cannot
    /// parse, whichever comes first; then the first value of these keys it
    /// refuses, the user's files first.
    fn read(common: &Path, env: &impl Fn(&str) -> Option<OsString>) -> Config {
        let home = env("HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
        let xdg = env("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".config")));
        let repo_file = common.join("config");
        // Read as text, as before: a file that is not UTF-8 adds nothing.
        let read = |file: &Path| read_text(file, CONFIG_CAP).map(String::into_bytes);
        let repo = read(&repo_file).unwrap_or_default();
        // Each file git reads, in its order, its role, and whether a tool
        // call's client may have written it.
        let mut files = Vec::new();
        let user = [
            xdg.as_ref().map(|x| x.join("git").join("config")),
            home.as_ref().map(|h| h.join(".gitconfig")),
        ];
        for file in user.into_iter().flatten() {
            let Ok(found) = leads(&file, false) else {
                continue;
            };
            if let Ok(text) = read(&found) {
                let theirs = within(&found);
                files.push((file, USER_CONFIG, text, theirs));
            }
        }
        files.push((repo_file.clone(), REPOSITORY_CONFIG, repo, true));
        let mut config = Config::default();
        // The repository's format, from its file alone: the first object
        // format git refuses, or the line it cannot parse, whichever comes
        // first, as git reads it in one pass and stops at either.
        let (_, _, repo, _) = &files[files.len() - 1];
        let mut format_refused = false;
        let parsed = parse_config(repo, |section, key, value| {
            if section == b"extensions" && key == b"objectformat" && !format_refused {
                match value {
                    Some(b"sha256") => config.sha256 = true,
                    Some(b"sha1") => config.sha256 = false,
                    _ => format_refused = true,
                }
            }
        });
        let format = if format_refused {
            Some(refuses("extensions.objectFormat"))
        } else {
            parsed.err().map(not_config)
        };
        // Each file's values in git's order, the last one read winning, and
        // what git refuses in it: the line it cannot parse, and the first
        // value of these keys.
        // `None` while unset (git's default file), `Some(None)` when set to
        // the empty value or a path not read (no file at all).
        let mut excludes: Option<(Option<PathBuf>, bool)> = None;
        let (mut syntax, mut value) = (None, None);
        for (n, (file, what, text, theirs)) in files.iter().enumerate() {
            let mut bad = None;
            let parsed = parse_config(text, |section, key, value| {
                if section != b"core" || bad.is_some() {
                    return;
                }
                match key {
                    b"ignorecase" | b"precomposeunicode" => {
                        let (name, flag) = if key == b"ignorecase" {
                            ("core.ignoreCase", &mut config.ignore_case)
                        } else {
                            ("core.precomposeUnicode", &mut config.precompose_unicode)
                        };
                        match config_bool(value) {
                            Some(set) => *flag = set,
                            None => bad = Some(refuses(name)),
                        }
                    }
                    b"excludesfile" => match value.ok_or_else(|| refuses("core.excludesFile")) {
                        Ok(value) => match expand(value, home.as_deref()) {
                            Ok(found) => excludes = Some((found, *theirs)),
                            Err(why) => bad = Some(why),
                        },
                        Err(why) => bad = Some(why),
                    },
                    _ => {}
                }
            });
            // The repository's line git cannot parse is its format's.
            let user = n + 1 < files.len();
            if let (Err(line), true, None) = (parsed, user, &syntax) {
                syntax = Some((file, *what, not_config(line)));
            }
            if let (Some(why), None) = (bad, &value) {
                value = Some((file, *what, why));
            }
        }
        // git parses every file before it reads a value: the user's when it
        // starts, the repository's for its format.
        let format = format.map(|why| (&repo_file, REPOSITORY_CONFIG, why));
        config.refused = syntax
            .or(format)
            .or(value)
            .map(|(file, what, why)| failed(file, Some(what), why));
        (config.excludes_file, config.excludes_theirs) = match excludes {
            Some(set) => set,
            None => (xdg.map(|x| x.join("git").join("ignore")), false),
        };
        config
    }
}

/// Why a lookup fails where git refuses a value of `key` (spelt as git's
/// documentation spells it). The value itself is never named.
fn refuses(key: &str) -> String {
    format!("git refuses its {key} setting")
}

/// Why a lookup fails where a configuration file is not in git's syntax at
/// `line`: from a shell, the line; in a tool call no line, which would tell
/// what a file outside the roots holds.
fn not_config(line: usize) -> String {
    if live::is_checked() {
        "it is not in git's configuration syntax".to_owned()
    } else {
        format!("line {line} is not in git's configuration syntax")
    }
}

/// `core.excludesFile`'s `value` as git expands it: `~` and `~/` to the
/// home; git's own prefix (`%(prefix)/`) is not read, and it and the empty
/// value name no file. A relative path is kept, for the working tree's
/// top, from which git reads it. `Err` is why the lookup fails where git's
/// expansion does, or reads what `explain` does not: `~` without a home,
/// which git fails for, and another user's home (`~name`), whose file git
/// reads for a user that exists and fails for one that does not, where
/// `explain` looks up no user.
fn expand(value: &[u8], home: Option<&Path>) -> Result<Option<PathBuf>, String> {
    if value.is_empty() || value.starts_with(b"%(prefix)/") {
        return Ok(None);
    }
    let Some(rest) = value.strip_prefix(b"~") else {
        return Ok(Some(PathBuf::from(OsStr::from_bytes(value))));
    };
    let rest = match rest {
        b"" => None,
        _ => match rest.strip_prefix(b"/") {
            Some(rest) => Some(rest),
            None => {
                return Err("core.excludesFile names another user's home (~name), \
                            which explain does not look up"
                    .to_owned());
            }
        },
    };
    let home = home.ok_or_else(|| refuses("core.excludesFile"))?;
    Ok(Some(match rest {
        Some(rest) => home.join(OsStr::from_bytes(rest)),
        None => home.to_owned(),
    }))
}

/// A boolean as git's `git_config_bool` reads it: a bare key (`None`) is
/// true, the empty value false; `true`, `yes`, `on` and `false`, `no`, `off`
/// in any case; else an integer as `strtoimax` reads it in base 0, with a
/// `k`, `m` or `g` suffix in any case, within an `int`, nonzero being true.
/// `None` for a value git refuses.
fn config_bool(value: Option<&[u8]>) -> Option<bool> {
    let Some(value) = value else {
        return Some(true);
    };
    if value.is_empty() {
        return Some(false);
    }
    let word = |words: [&[u8]; 3]| words.iter().any(|w| value.eq_ignore_ascii_case(w));
    if word([b"true", b"yes", b"on"]) {
        return Some(true);
    }
    if word([b"false", b"no", b"off"]) {
        return Some(false);
    }
    config_int(value).map(|n| n != 0)
}

/// An integer as git's `git_parse_int` reads it: `strtoimax` in base 0
/// (leading white space, a sign, `0x` for hexadecimal, `0` for octal), then
/// nothing or a `k`, `m` or `g` in any case, the product within an `int`.
fn config_int(value: &[u8]) -> Option<i64> {
    // C's `isspace`, as `strtoimax` skips it.
    let start = value
        .iter()
        .position(|b| !matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'))?;
    let mut rest = &value[start..];
    let negative = match rest.first() {
        Some(b'-') => {
            rest = &rest[1..];
            true
        }
        Some(b'+') => {
            rest = &rest[1..];
            false
        }
        _ => false,
    };
    let hex = matches!(rest, [b'0', b'x' | b'X', d, ..] if d.is_ascii_hexdigit());
    let (radix, digits) = if hex {
        (16, &rest[2..])
    } else if rest.first() == Some(&b'0') {
        (8, rest)
    } else {
        (10, rest)
    };
    let len = digits
        .iter()
        .take_while(|b| char::from(**b).is_digit(radix))
        .count();
    if len == 0 {
        return None;
    }
    // Past `intmax_t`, `strtoimax` gives ERANGE, which git refuses; past an
    // `int`, git refuses it all the same.
    let mut magnitude: i128 = 0;
    for b in &digits[..len] {
        let digit = char::from(*b).to_digit(radix)?;
        magnitude = magnitude * i128::from(radix) + i128::from(digit);
        if magnitude > i128::from(i64::MAX) + 1 {
            return None;
        }
    }
    let number = if negative { -magnitude } else { magnitude };
    if number > i128::from(i64::MAX) {
        return None;
    }
    let unit = &digits[len..];
    let factor: i128 = if unit.is_empty() {
        1
    } else if unit.eq_ignore_ascii_case(b"k") {
        1 << 10
    } else if unit.eq_ignore_ascii_case(b"m") {
        1 << 20
    } else if unit.eq_ignore_ascii_case(b"g") {
        1 << 30
    } else {
        return None;
    };
    let product = number * factor;
    i32::try_from(product).ok().map(i64::from)
}

/// Each `section`, `key` and value of a git configuration file's `text`,
/// read as git's config parser reads it, to `found`: the section's name in
/// lower case, with a subsection after a dot as written (`core.x` for
/// `[core "x"]` or `[core.x]`, never `core`); the key in lower case; the
/// value with white space at its ends removed, comments outside double
/// quotes cut, quotes removed and git's escapes read, a line ending in `\`
/// continued, or `None` for a bare key. A key before any section is
/// skipped, as git skips it. The line git would stop at is the error.
fn parse_config(
    text: &[u8],
    mut found: impl FnMut(&[u8], &[u8], Option<&[u8]>),
) -> Result<(), usize> {
    let mut source = Source::new(text);
    // A byte order mark at the start is skipped; a part of one is refused.
    if text.starts_with(&[0xef, 0xbb, 0xbf]) {
        source.at = 3;
    } else if text.first() == Some(&0xef) {
        return Err(1);
    }
    let mut section: Option<Vec<u8>> = None;
    let mut comment = false;
    loop {
        let c = source.next();
        if c == b'\n' {
            if source.eof {
                return Ok(());
            }
            comment = false;
            continue;
        }
        if comment || is_space(c) {
            continue;
        }
        if c == b'#' || c == b';' {
            comment = true;
            continue;
        }
        if c == b'[' {
            section = Some(source.section().ok_or(source.line)?);
            continue;
        }
        if !c.is_ascii_alphabetic() {
            return Err(source.line);
        }
        let (key, value) = source.entry(c).ok_or(source.line)?;
        if let Some(section) = &section {
            found(section, &key, value.as_deref());
        }
    }
}

/// git's `isspace`, which its config parser uses: neither `\v` nor `\f`.
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

/// A byte of a section's or key's name, as git's `iskeychar`.
fn is_key_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-'
}

/// A configuration file's bytes as git's config parser reads them: CRLF
/// as one `\n`, and a `\n` at the end, ever after; `line` the line read.
struct Source<'a> {
    text: &'a [u8],
    at: usize,
    eof: bool,
    line: usize,
}

impl<'a> Source<'a> {
    fn new(text: &'a [u8]) -> Self {
        Source {
            text,
            at: 0,
            eof: false,
            line: 1,
        }
    }

    /// The next byte, as git's `get_next_char`.
    fn next(&mut self) -> u8 {
        let Some(&c) = self.text.get(self.at) else {
            self.eof = true;
            self.line += 1;
            return b'\n';
        };
        self.at += 1;
        let c = if c == b'\r' && self.text.get(self.at) == Some(&b'\n') {
            self.at += 1;
            b'\n'
        } else {
            c
        };
        if c == b'\n' {
            self.line += 1;
        }
        c
    }

    /// The rest of a section's header after its `[`, as git's
    /// `get_base_var`; `None` where git refuses it.
    fn section(&mut self) -> Option<Vec<u8>> {
        let mut name = Vec::new();
        loop {
            let c = self.next();
            if self.eof {
                return None;
            }
            if c == b']' {
                break;
            }
            if is_space(c) {
                self.subsection(&mut name, c)?;
                break;
            }
            if !is_key_char(c) && c != b'.' {
                return None;
            }
            name.push(c.to_ascii_lowercase());
        }
        (!name.is_empty()).then_some(name)
    }

    /// A subsection, `"x"]` after white space, as git's
    /// `get_extended_base_var`.
    fn subsection(&mut self, name: &mut Vec<u8>, mut c: u8) -> Option<()> {
        loop {
            if c == b'\n' {
                self.line -= 1;
                return None;
            }
            c = self.next();
            if !is_space(c) {
                break;
            }
        }
        if c != b'"' {
            return None;
        }
        name.push(b'.');
        loop {
            let mut c = self.next();
            if c == b'\n' {
                self.line -= 1;
                return None;
            }
            if c == b'"' {
                break;
            }
            if c == b'\\' {
                c = self.next();
                if c == b'\n' {
                    self.line -= 1;
                    return None;
                }
            }
            name.push(c);
        }
        (self.next() == b']').then_some(())
    }

    /// A key from its first byte `first` and its value, as git's
    /// `get_value`; `None` where git refuses the line.
    fn entry(&mut self, first: u8) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
        let mut key = vec![first.to_ascii_lowercase()];
        let mut c;
        loop {
            c = self.next();
            if self.eof || !is_key_char(c) {
                break;
            }
            key.push(c.to_ascii_lowercase());
        }
        while c == b' ' || c == b'\t' {
            c = self.next();
        }
        if c == b'\n' {
            return Some((key, None));
        }
        if c != b'=' {
            return None;
        }
        self.value().map(|value| (key, Some(value)))
    }

    /// A value after its `=`, as git's `parse_value`.
    fn value(&mut self) -> Option<Vec<u8>> {
        let mut value = Vec::new();
        let (mut quote, mut comment) = (false, false);
        // Where trailing white space outside quotes began, if any.
        let mut trim: Option<usize> = None;
        loop {
            let mut c = self.next();
            if c == b'\n' {
                if quote {
                    self.line -= 1;
                    return None;
                }
                if let Some(len) = trim {
                    value.truncate(len);
                }
                return Some(value);
            }
            if comment {
                continue;
            }
            if is_space(c) && !quote {
                if trim.is_none() && !value.is_empty() {
                    trim = Some(value.len());
                }
                if !value.is_empty() {
                    value.push(c);
                }
                continue;
            }
            if !quote && (c == b';' || c == b'#') {
                comment = true;
                continue;
            }
            trim = None;
            if c == b'\\' {
                c = match self.next() {
                    b'\n' => continue,
                    b't' => b'\t',
                    b'b' => 0x08,
                    b'n' => b'\n',
                    c @ (b'\\' | b'"') => c,
                    _ => return None,
                };
                value.push(c);
                continue;
            }
            if c == b'"' {
                quote = !quote;
                continue;
            }
            value.push(c);
        }
    }
}

/// `key` (lower case) in the `[core]` section of a git configuration file,
/// read as git reads it ([`parse_config`]): the last value, `""` for a bare
/// key; `None` where the key is not there or git cannot parse the file.
#[cfg(test)]
fn core_value(text: &str, key: &str) -> Option<String> {
    let mut last = None;
    parse_config(text.as_bytes(), |section, name, value| {
        if section == b"core" && name == key.as_bytes() {
            last = Some(String::from_utf8_lossy(value.unwrap_or_default()).into_owned());
        }
    })
    .ok()?;
    last
}

/// `name`, one component of a path, as git composes it where
/// `core.precomposeUnicode` is set: what macOS's iconv makes of it from
/// `UTF-8-MAC`. A base character is joined to the combining marks that
/// follow it (canonical composition, without the decomposition NFC does
/// first, so a singleton such as U+212B stays as it is), except into the
/// composites Unicode added after version 3.2, which that table lacks: those
/// beyond the Basic Multilingual Plane, and Balinese. A name that is not
/// UTF-8 stays as its bytes, as git leaves it.
fn precompose(name: &[u8]) -> Cow<'_, [u8]> {
    use unicode_normalization::char::{canonical_combining_class, compose};

    let text = match std::str::from_utf8(name) {
        Ok(text) if !text.is_ascii() => text,
        _ => return Cow::Borrowed(name),
    };
    let known = |c: char| u32::from(c) < 0x1_0000 && !('\u{1b00}'..='\u{1b7f}').contains(&c);
    let mut chars: Vec<char> = Vec::with_capacity(text.len());
    // The last starter, and the class of the last character kept after it.
    let mut starter: Option<usize> = None;
    let mut last_class = 0;
    for c in text.chars() {
        let class = canonical_combining_class(c);
        if let Some(s) = starter {
            // Blocked by a character between, of class 0 or one not below
            // this one's.
            let blocked = chars.len() > s + 1 && (last_class == 0 || last_class >= class);
            if let Some(joined) = compose(chars[s], c).filter(|&j| !blocked && known(j)) {
                chars[s] = joined;
                continue;
            }
        }
        if class == 0 {
            starter = Some(chars.len());
        }
        last_class = class;
        chars.push(c);
    }
    let composed: String = chars.into_iter().collect();
    if composed == text {
        Cow::Borrowed(name)
    } else {
        Cow::Owned(composed.into_bytes())
    }
}

/// Whether the path at `rel` below `root` is ignored, and precious: `rel`
/// its components on the disk, by which the ignore files on the way are
/// opened, and `composed` the names git compares, by which the patterns are
/// matched and each `.gitignore`'s place is known.
fn ignored(
    root: &Path,
    common: &Path,
    config: &Config,
    rel: &[&[u8]],
    composed: &[Cow<'_, [u8]>],
    is_dir: bool,
) -> Result<(bool, bool), String> {
    let parse = Ignore {
        support_precious: true,
    };
    // What is left of the lookup's budget for its ignore files. A tool call
    // has one for those within its roots and one for those outside, so that
    // what is outside never decides whether a file within, which a client may
    // write, still fits.
    let mut left = [IGNORE_BUDGET; 2];
    let mut read = |file: &Path, follow| {
        let left = &mut left[usize::from(within(file))];
        read_ignore(file, left, follow)
    };
    // The excludes file, then `info/exclude`, as gix-ignore's
    // `Search::from_git_dir` adds them (it reads them unbounded). As in git,
    // a file that is absent or below a file that is not a directory (a
    // `~/.config/git` file) adds nothing, and a directory fails the lookup,
    // as git exits 128 for it ("cannot use ... as an exclude file"). A
    // relative excludes file is read from the working tree's top, as git
    // reads it from wherever it runs.
    let mut search = gix_ignore::Search::default();
    let excludes = config.excludes_file.iter().map(|file| {
        let file = root.join(file);
        let found = leads(&file, config.excludes_theirs);
        (file, "the excludes file", found)
    });
    let exclude = common.join("info").join("exclude");
    let global = excludes.chain([(exclude.clone(), "info/exclude", Ok(exclude))]);
    for (file, what, found) in global {
        match found.and_then(|found| read(&found, true)) {
            Ok(text) => {
                refused_line(&text, true)
                    .map_err(|line| failed(&file, Some(what), refused(line)))?;
                search
                    .add_patterns_buffer(&text, file, None, parse)
                    .map_err(|e| e.to_string())?;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(e) if e.kind() == io::ErrorKind::IsADirectory => {
                let why = "it is a directory, which git cannot use as an exclude file";
                return Err(failed(&file, Some(what), why));
            }
            Err(e) => return Err(failed(&file, Some(what), e)),
        }
    }
    let case = if config.ignore_case {
        Case::Fold
    } else {
        Case::Sensitive
    };
    // Each .gitignore from the root down to the path's directory, opened by
    // its name on the disk, and placed by the names git compares: a nested
    // file's patterns are relative to its directory.
    let (mut dir, mut place) = (root.to_owned(), root.to_owned());
    let dirs = rel.len().saturating_sub(usize::from(!is_dir));
    for depth in 0..=dirs.min(rel.len()) {
        if depth > 0 {
            dir.push(OsStr::from_bytes(rel[depth - 1]));
            place.push(OsStr::from_bytes(&composed[depth - 1]));
        }
        // Not followed through a link, which reads as absent.
        let file = dir.join(".gitignore");
        match read(&file, false) {
            Ok(text) => {
                refused_line(&text, true).map_err(|line| failed(&file, None, refused(line)))?;
                search
                    .add_patterns_buffer(&text, place.join(".gitignore"), Some(root), parse)
                    .map_err(|e| e.to_string())?;
            }
            // As git: a `.gitignore` that is absent, a directory, or below
            // a file that is not a directory adds nothing.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::IsADirectory
                        | io::ErrorKind::NotADirectory
                ) => {}
            Err(e) => return Err(failed(&file, None, e)),
        }
    }
    // A directory git ignores hides what is under it; else the path itself.
    // A stopped call stops before the next pattern: one match of a pattern
    // within the caps is the most it waits for (P5-SEC-08).
    let mut prefix = Vec::new();
    for (n, name) in composed.iter().enumerate() {
        if n > 0 {
            prefix.push(b'/');
        }
        prefix.extend_from_slice(name);
        let last = n + 1 == composed.len();
        let matched = deciding(
            &search,
            &prefix,
            Some(!last || is_dir),
            case,
            &live::cancelled,
        )
        .map_err(|Stopped| "the lookup was stopped".to_owned())?;
        if let Some(m) = matched.filter(|m| !m.pattern.is_negative()) {
            return Ok((true, m.kind == gix_ignore::Kind::Precious));
        }
    }
    Ok((false, false))
}

/// Whether the repository's index tracks a file at or under `rel`, the
/// names git compares; and, where it does not as the path lies below a
/// sparse index's directory entry, how many of `rel`'s components the entry
/// spans.
fn tracked_inside(
    git_dir: &Path,
    config: &Config,
    rel: &[Cow<'_, [u8]>],
) -> Result<(bool, Option<usize>), String> {
    let file = git_dir.join("index");
    if !exists(&file) {
        return Ok((false, None));
    }
    // SHA-256 repositories say so in their configuration.
    let hash_len = if config.sha256 { 32 } else { 20 };
    let prefix = rel.join(&b'/');
    let mut sparse = None;
    let mut inside = |path: &[u8]| {
        let dir = path.strip_suffix(b"/").unwrap_or(path);
        let hit = prefix.is_empty()
            || dir == prefix.as_slice()
            || path
                .strip_prefix(prefix.as_slice())
                .is_some_and(|rest| rest.first() == Some(&b'/'));
        // A sparse index keeps a directory outside the sparse checkout as
        // one entry, `dir/`, which lists none of the files it stands for:
        // git's own answer below it needs the tree the entry names, which
        // is not read. Nothing below it reads as tracked, and the facts say
        // why.
        if !hit && path.ends_with(b"/") && prefix.starts_with(path) {
            sparse = Some(dir.split(|&b| b == b'/').count());
        }
        hit
    };
    // The index at `file`, as far as `inside` reads it.
    let mut read = |file: &Path| {
        INDEX_READS.set(INDEX_READS.get() + 1);
        let failed = |why: &dyn Display| failed(file, Some("the index"), why);
        let bytes = read_regular(file, INDEX_CAP, true).map_err(|e| failed(&e))?;
        read_index(&bytes, hash_len, &mut inside).map_err(|e| {
            if live::is_checked() {
                // `e` may hold the version the file gives.
                failed(&"not an index of version 2 to 4, or a damaged one")
            } else {
                failed(&e)
            }
        })
    };
    let hit = match read(&file)? {
        Index::Hit => true,
        Index::Miss { shared: None } => false,
        // A split index keeps most entries in the shared index it names.
        // Its deletions are not applied: a file removed since the split
        // still counts as tracked.
        Index::Miss { shared: Some(name) } => {
            let file = git_dir.join(format!("sharedindex.{name}"));
            matches!(read(&file)?, Index::Hit)
        }
    };
    Ok((hit, sparse.filter(|_| !hit)))
}

/// What an index file answered.
enum Index {
    /// An entry's path was the one asked for.
    Hit,
    /// None was; a split index names its shared index (the hash, in hex).
    Miss { shared: Option<String> },
}

/// Reads the entries of a git index file (git's `gitformat-index`,
/// versions 2 to 4) until `hit` answers true for a path: each entry's
/// path is in the fixed fields' wake, NUL-terminated and padded to a
/// multiple of eight bytes, except in version 4, which drops the padding
/// and stores each path as the bytes it keeps of the one before and its
/// own suffix. `hash_len` is the object format's: 20 bytes for SHA-1, 32
/// for SHA-256. The checksum is not verified.
fn read_index(
    bytes: &[u8],
    hash_len: usize,
    hit: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<Index, String> {
    let truncated = || "the index file is truncated".to_owned();
    let u32_at = |at: usize| -> Result<u32, String> {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(truncated)
    };
    if bytes.get(..4) != Some(b"DIRC".as_slice()) {
        return Err("not a git index file".to_owned());
    }
    let version = u32_at(4)?;
    if !(2..=4).contains(&version) {
        return Err(format!("index version {version}, of which 2 to 4 are read"));
    }
    let count = u32_at(8)?;
    let mut at = 12usize;
    let mut path: Vec<u8> = Vec::new();
    for _ in 0..count {
        // ctime, mtime, dev, ino, mode, uid, gid and size: ten 32-bit
        // fields; then the object name and the flags.
        let flags_at = at + 40 + hash_len;
        let flags = bytes
            .get(flags_at..flags_at + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
            .ok_or_else(truncated)?;
        let mut name_at = flags_at + 2;
        // The extended flags, from version 3.
        if version >= 3 && flags & 0x4000 != 0 {
            name_at += 2;
        }
        if version == 4 {
            let (strip, used) = varint(bytes.get(name_at..).ok_or_else(truncated)?)
                .ok_or_else(|| "a bad path prefix in the index".to_owned())?;
            name_at += used;
            let keep = usize::try_from(strip)
                .ok()
                .and_then(|strip| path.len().checked_sub(strip))
                .ok_or_else(|| "a path prefix longer than the path before it".to_owned())?;
            path.truncate(keep);
            let end = nul(bytes, name_at).ok_or_else(truncated)?;
            path.extend_from_slice(&bytes[name_at..end]);
            at = end + 1;
        } else {
            let end = nul(bytes, name_at).ok_or_else(truncated)?;
            path.clear();
            path.extend_from_slice(&bytes[name_at..end]);
            // The entry, its name and one to eight NULs: a multiple of 8.
            at += (end - at + 8) & !7;
        }
        if hit(&path) {
            return Ok(Index::Hit);
        }
    }
    // The extensions, each a signature, a 32-bit length and its data, up
    // to the checksum; a split index's `link` starts with its shared
    // index's hash.
    let end = bytes.len().saturating_sub(hash_len);
    let mut shared = None;
    while at + 8 <= end {
        let len = usize::try_from(u32_at(at + 4)?).map_err(|e| e.to_string())?;
        if &bytes[at..at + 4] == b"link" {
            let hash = bytes.get(at + 8..at + 8 + hash_len).ok_or_else(truncated)?;
            shared = Some(hash.iter().fold(String::new(), |mut hex, b| {
                let _ = write!(hex, "{b:02x}");
                hex
            }));
        }
        at = at.saturating_add(8).saturating_add(len);
    }
    Ok(Index::Miss { shared })
}

/// The index of the first NUL at or after `from`.
fn nul(bytes: &[u8], from: usize) -> Option<usize> {
    let rest = bytes.get(from..)?;
    rest.iter().position(|&b| b == 0).map(|i| from + i)
}

/// Git's offset varint (`varint.c`): seven bits a byte, most significant
/// first, each continued byte adding one; the value and the bytes it took.
fn varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut used = 0;
    let mut byte = *bytes.first()?;
    used += 1;
    let mut value = u64::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        value = value.checked_add(1)?;
        if value >> 57 != 0 {
            return None;
        }
        byte = *bytes.get(used)?;
        used += 1;
        value = (value << 7) | u64::from(byte & 0x7f);
    }
    Some((value, used))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use duscope_testkit::TestEnv;

    use super::{Config, GitFacts, IGNORE_BUDGET, INDEX_CAP, Index, core_value, facts, read_index};

    /// An entry's fixed fields: zeros, then its flags.
    fn fixed(hash_len: usize, flags: u16) -> Vec<u8> {
        let mut entry = vec![0u8; 40 + hash_len];
        entry.extend(flags.to_be_bytes());
        entry
    }

    fn header(version: u32, count: usize) -> Vec<u8> {
        let mut bytes = b"DIRC".to_vec();
        bytes.extend(version.to_be_bytes());
        bytes.extend(u32::try_from(count).unwrap().to_be_bytes());
        bytes
    }

    /// An index of `paths` in version 2 (or 3, the first entry with the
    /// extended flags), then `extensions` and a checksum of zeros.
    fn padded(version: u32, paths: &[&str], hash_len: usize, extensions: &[u8]) -> Vec<u8> {
        let mut bytes = header(version, paths.len());
        for (i, path) in paths.iter().enumerate() {
            let start = bytes.len();
            let extended = version == 3 && i == 0;
            let flags =
                u16::try_from(path.len().min(0xfff)).unwrap() | if extended { 0x4000 } else { 0 };
            bytes.extend(fixed(hash_len, flags));
            if extended {
                bytes.extend(0x2000u16.to_be_bytes());
            }
            bytes.extend(path.as_bytes());
            let len = bytes.len() - start;
            bytes.resize(start + ((len + 8) & !7), 0);
        }
        bytes.extend(extensions);
        bytes.extend(vec![0u8; hash_len]);
        bytes
    }

    /// Git's offset varint, as `varint.c` encodes it.
    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = vec![u8::try_from(value & 0x7f).unwrap()];
        value >>= 7;
        while value != 0 {
            value -= 1;
            out.push(0x80 | u8::try_from(value & 0x7f).unwrap());
            value >>= 7;
        }
        out.reverse();
        out
    }

    /// An index of `paths` in version 4: each path as what it strips of the
    /// one before and its suffix.
    fn compressed(paths: &[&str]) -> Vec<u8> {
        let mut bytes = header(4, paths.len());
        let mut before: &[u8] = b"";
        for path in paths {
            let path = path.as_bytes();
            let common = before.iter().zip(path).take_while(|(a, b)| a == b).count();
            bytes.extend(fixed(20, 0));
            bytes.extend(varint((before.len() - common) as u64));
            bytes.extend(&path[common..]);
            bytes.push(0);
            before = path;
        }
        bytes.extend([0u8; 20]);
        bytes
    }

    /// Whether the index tracks a file at or under `rel`, as
    /// `tracked_inside` asks.
    fn tracks(bytes: &[u8], hash_len: usize, rel: &str) -> bool {
        let prefix = rel.as_bytes();
        let mut inside = |path: &[u8]| {
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.first() == Some(&b'/'))
                || (path.ends_with(b"/") && prefix.starts_with(path))
        };
        matches!(
            read_index(bytes, hash_len, &mut inside).unwrap(),
            Index::Hit
        )
    }

    #[test]
    fn p2_qry_04_index_files_of_each_version_are_read() {
        let paths = [
            "a/b.txt",
            "src/lib/a.rs",
            "src/lib/b.rs",
            "src/main.rs",
            "vendor/",
        ];
        for (name, bytes, hash_len) in [
            ("v2", padded(2, &paths, 20, &[]), 20),
            ("v3", padded(3, &paths, 20, &[]), 20),
            ("v2, SHA-256", padded(2, &paths, 32, &[]), 32),
            ("v4", compressed(&paths), 20),
        ] {
            for rel in [
                "a",
                "a/b.txt",
                "src",
                "src/lib",
                "src/main.rs",
                "vendor/x/y",
            ] {
                assert!(tracks(&bytes, hash_len, rel), "{name}: {rel}");
            }
            // By whole components only.
            for rel in ["a/b", "sr", "src/li", "tests"] {
                assert!(!tracks(&bytes, hash_len, rel), "{name}: {rel}");
            }
        }
        // A name of 0xfff bytes or more is read to its NUL.
        let long = "d/".to_owned() + &"x".repeat(5000);
        assert!(tracks(&padded(2, &[long.as_str(), "z"], 20, &[]), 20, "z"));
    }

    #[test]
    fn p2_qry_04_a_split_index_names_its_shared_index() {
        let mut link = b"link".to_vec();
        link.extend(20u32.to_be_bytes());
        link.extend((0u8..20).collect::<Vec<u8>>());
        let bytes = padded(2, &["new.txt"], 20, &link);
        let mut never = |_: &[u8]| false;
        match read_index(&bytes, 20, &mut never).unwrap() {
            Index::Miss { shared } => assert_eq!(
                shared.as_deref(),
                Some("000102030405060708090a0b0c0d0e0f10111213")
            ),
            Index::Hit => panic!("no entry was asked for"),
        }
    }

    #[test]
    fn p2_qry_04_a_damaged_index_is_an_error() {
        let mut any = |_: &[u8]| false;
        let good = padded(2, &["a.txt", "b.txt"], 20, &[]);
        assert!(read_index(&good[..good.len() - 30], 20, &mut any).is_err());
        assert!(read_index(b"DIRX\0\0\0\x02\0\0\0\0", 20, &mut any).is_err());
        let mut five = good.clone();
        five[7] = 5;
        assert!(read_index(&five, 20, &mut any).is_err());
        // A version-4 prefix longer than the path before it.
        let mut bad = header(4, 1);
        bad.extend(fixed(20, 0));
        bad.extend(varint(3));
        bad.extend(b"x\0");
        assert!(read_index(&bad, 20, &mut any).is_err());
    }

    /// Runs git in `dir`; false where git is missing or refuses (an object
    /// format it predates).
    fn git(env: &TestEnv, dir: &Path, args: &[&str]) -> bool {
        match env.command("git").args(args).current_dir(dir).output() {
            Ok(out) if out.status.success() => true,
            Ok(out) => {
                duscope_testkit::skip(&format!(
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
                false
            }
            Err(e) => {
                duscope_testkit::skip(&format!("no git here ({e})"));
                false
            }
        }
    }

    /// A repository case: its name, git init's arguments and the commands
    /// run after it.
    type Case<'a> = (&'a str, &'a [&'a str], &'a [&'a [&'a str]]);

    #[test]
    fn p2_qry_04_git_writes_indexes_this_reads() {
        let env = TestEnv::new();
        let home = env.home();
        let vars = |name: &str| match name {
            "HOME" => Some(OsString::from(&home)),
            _ => None,
        };
        // Version 4, a split index, and the SHA-256 object format.
        let cases: [Case<'_>; 3] = [
            (
                "v4",
                &["init", "-q"],
                &[&["update-index", "--index-version", "4"]],
            ),
            (
                "split",
                &["init", "-q"],
                &[&["update-index", "--split-index"]],
            ),
            ("sha256", &["init", "-q", "--object-format=sha256"], &[]),
        ];
        for (name, init, after) in cases {
            let repo = env.tmp_dir().join(name);
            fs::create_dir_all(repo.join("src/deep")).unwrap();
            fs::create_dir_all(repo.join("scratch")).unwrap();
            fs::write(repo.join("src/deep/a.rs"), b"a").unwrap();
            fs::write(repo.join("src/b.rs"), b"b").unwrap();
            fs::write(repo.join("scratch/notes"), b"n").unwrap();
            if !git(&env, &repo, init) || !git(&env, &repo, &["add", "src/deep/a.rs"]) {
                return;
            }
            for args in after {
                assert!(git(&env, &repo, args), "{name}: {args:?}");
            }
            // After the split, a new entry lands in the index itself and
            // the older one stays in the shared index.
            assert!(git(&env, &repo, &["add", "src/b.rs"]), "{name}");
            if name == "split" {
                let shared = fs::read_dir(repo.join(".git")).unwrap().any(|e| {
                    e.unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("sharedindex.")
                });
                assert!(shared, "git wrote no shared index");
            }
            let repo = fs::canonicalize(&repo).unwrap();
            let tracked = |rel: &str, is_dir: bool| {
                facts(&repo.join(rel), is_dir, vars)
                    .unwrap()
                    .unwrap()
                    .tracked_inside
            };
            assert!(tracked("src", true), "{name}");
            assert!(tracked("src/deep", true), "{name}");
            assert!(tracked("src/b.rs", false), "{name}");
            assert!(!tracked("scratch", true), "{name}");
        }
    }

    /// How long `facts` may take before a test fails: a read blocked on a
    /// FIFO would otherwise hang the suite.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// `facts` of the file `f` in `repo`, with `home` as `HOME`, on a
    /// thread of its own; the test fails if it has not returned within
    /// [`PATIENCE`]. A thread left blocked ends with the test process.
    fn facts_within(repo: &Path, home: &Path) -> Result<Option<GitFacts>, String> {
        let (path, home) = (repo.join("f"), home.to_owned());
        let (tx, rx) = mpsc::channel();
        let asked = path.clone();
        thread::spawn(move || {
            let vars = |name: &str| (name == "HOME").then(|| OsString::from(&home));
            let _ = tx.send(facts(&path, false, vars));
        });
        rx.recv_timeout(PATIENCE)
            .unwrap_or_else(|_| panic!("facts of {} blocked", asked.display()))
    }

    /// A repository whose git directory is made by hand (git is not
    /// needed), holding the file `f`.
    fn repo(env: &TestEnv, name: &str) -> PathBuf {
        let repo = env.tmp_dir().join(name);
        fs::create_dir_all(repo.join(".git").join("info")).unwrap();
        fs::write(repo.join("f"), b"f").unwrap();
        repo
    }

    fn mkfifo(env: &TestEnv, path: &Path) {
        let made = env.command("mkfifo").arg(path).status().unwrap();
        assert!(made.success(), "mkfifo {}", path.display());
    }

    /// The three ignore files a repository can hand `explain`: a
    /// `.gitignore` in its tree, its `info/exclude`, and the excludes file
    /// its own configuration names.
    const IGNORE_FILES: [&str; 3] = [".gitignore", "info/exclude", "core.excludesFile"];

    /// Where `repo` reads the ignore file `which` from, its configuration
    /// written to name it.
    fn ignore_file(repo: &Path, which: &str) -> PathBuf {
        match which {
            ".gitignore" => repo.join(".gitignore"),
            "info/exclude" => repo.join(".git").join("info").join("exclude"),
            _ => {
                let file = repo.join("ignores");
                let config = format!("[core]\n\texcludesFile = {}\n", file.display());
                fs::write(repo.join(".git").join("config"), config).unwrap();
                file
            }
        }
    }

    #[test]
    fn p5_sec_03_a_fifo_as_an_ignore_file_fails_the_lookup_without_blocking() {
        let env = TestEnv::new();
        for which in IGNORE_FILES {
            let repo = repo(&env, &which.replace(['/', '.'], "_"));
            let fifo = ignore_file(&repo, which);
            mkfifo(&env, &fifo);
            let error = facts_within(&repo, &env.home()).unwrap_err();
            assert!(
                error.starts_with(&format!("{}: ", fifo.display()))
                    && error.ends_with("not a regular file"),
                "{which}: {error}"
            );
        }
    }

    #[test]
    fn p5_sec_03_a_link_to_dev_zero_as_an_ignore_file_is_never_read() {
        let env = TestEnv::new();
        for which in IGNORE_FILES {
            let repo = repo(&env, &which.replace(['/', '.'], "_"));
            let link = ignore_file(&repo, which);
            symlink("/dev/zero", &link).unwrap();
            let found = facts_within(&repo, &env.home());
            if which == ".gitignore" {
                // Not followed: the repository has no .gitignore.
                assert!(!found.unwrap().unwrap().ignored, "{which}");
            } else {
                let error = found.unwrap_err();
                assert!(
                    error.starts_with(&format!("{}: ", link.display()))
                        && error.ends_with("not a regular file"),
                    "{which}: {error}"
                );
            }
        }
    }

    #[test]
    fn p5_sec_03_an_index_over_its_cap_fails_the_lookup_unread() {
        // Sparse files: they take no room on disk, and a read of either
        // would take a gibibyte of memory.
        let env = TestEnv::new();
        let repo = repo(&env, "index");
        let index = repo.join(".git").join("index");
        fs::File::create(&index)
            .unwrap()
            .set_len(INDEX_CAP + 1)
            .unwrap();
        let error = facts_within(&repo, &env.home()).unwrap_err();
        assert_eq!(
            error,
            format!(
                "{}: more than {INDEX_CAP} bytes, the most read of this file",
                index.display()
            )
        );
        // A split index's shared index has the same cap.
        let mut link = b"link".to_vec();
        link.extend(20u32.to_be_bytes());
        link.extend([0u8; 20]);
        fs::write(&index, padded(2, &["other"], 20, &link)).unwrap();
        let shared = repo
            .join(".git")
            .join(format!("sharedindex.{}", "00".repeat(20)));
        fs::File::create(&shared)
            .unwrap()
            .set_len(INDEX_CAP + 1)
            .unwrap();
        let error = facts_within(&repo, &env.home()).unwrap_err();
        assert!(
            error.starts_with(&format!("{}: more than", shared.display())),
            "{error}"
        );
    }

    #[test]
    fn p5_sec_03_ignore_files_past_one_lookups_budget_fail_it_unread() {
        // Five ignore files of a quarter of the budget each, far under what
        // one file could hold: the excludes file, `info/exclude` and a
        // `.gitignore` at each of the three levels above `a/b/f`.
        let env = TestEnv::new();
        let repo = repo(&env, "budget");
        let below = repo.join("a").join("b");
        fs::create_dir_all(&below).unwrap();
        fs::write(below.join("f"), b"f").unwrap();
        let quarter = usize::try_from(IGNORE_BUDGET / 4).unwrap();
        // `f`, then a comment to the quarter's length.
        let patterns = format!("f\n#{}\n", "-".repeat(quarter - 4));
        for file in [
            ignore_file(&repo, "core.excludesFile"),
            ignore_file(&repo, "info/exclude"),
            repo.join(".gitignore"),
            repo.join("a").join(".gitignore"),
        ] {
            fs::write(file, &patterns).unwrap();
        }
        // Four quarters meet the budget: all are read.
        assert!(facts_within(&below, &env.home()).unwrap().unwrap().ignored);
        // The fifth passes it and is refused by its length. Unreadable to
        // all but root, it shows it was never opened.
        let last = below.join(".gitignore");
        fs::write(&last, &patterns).unwrap();
        if duscope_walk::effective_uid() != 0 {
            fs::set_permissions(&last, fs::Permissions::from_mode(0o000)).unwrap();
        }
        let error = facts_within(&below, &env.home()).unwrap_err();
        assert_eq!(
            error,
            format!(
                "{}: with this file, the ignore files hold more than {IGNORE_BUDGET} bytes, \
                 the most read of them in one lookup",
                last.display()
            )
        );
    }

    #[test]
    fn p5_sec_03_an_ignore_file_below_a_regular_file_is_absent() {
        // `.git/info`, then `~/.config/git` in the test's own home, as a
        // regular file: `info/exclude` and the default excludes file lie
        // below a file and add nothing, as gix-ignore read them, and the
        // `.gitignore` still answers.
        for file in [".git/info", "home/.config/git"] {
            let env = TestEnv::new();
            let repo = repo(&env, "below_a_file");
            fs::write(repo.join(".gitignore"), "f\n").unwrap();
            let file = match file.strip_prefix("home/") {
                Some(rest) => env.home().join(rest),
                None => repo.join(file),
            };
            if file.is_dir() {
                fs::remove_dir(&file).unwrap();
            }
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, b"").unwrap();
            let found = facts_within(&repo, &env.home());
            assert!(found.unwrap().unwrap().ignored, "{}", file.display());
        }
    }

    #[test]
    fn p5_sec_03_a_gitignore_that_is_a_link_is_absent() {
        let env = TestEnv::new();
        let repo = repo(&env, "linked");
        fs::write(repo.join("patterns"), "f\n").unwrap();
        symlink("patterns", repo.join(".gitignore")).unwrap();
        let found = facts_within(&repo, &env.home()).unwrap().unwrap();
        assert!(!found.ignored, "the link was followed");
        // The same patterns in the file itself ignore `f`.
        fs::remove_file(repo.join(".gitignore")).unwrap();
        fs::rename(repo.join("patterns"), repo.join(".gitignore")).unwrap();
        assert!(facts_within(&repo, &env.home()).unwrap().unwrap().ignored);
    }

    #[test]
    fn p5_sec_03_a_gitconfig_that_is_a_link_is_still_read() {
        // A configuration kept with the user's dotfiles and linked into the
        // home, naming an excludes file that ignores `f`.
        let env = TestEnv::new();
        let repo = repo(&env, "repo");
        let dotfiles = env.tmp_dir().join("dotfiles");
        fs::create_dir_all(&dotfiles).unwrap();
        fs::write(dotfiles.join("ignore"), "f\n").unwrap();
        let config = format!(
            "[core]\n\texcludesFile = {}\n",
            dotfiles.join("ignore").display()
        );
        fs::write(dotfiles.join("gitconfig"), config).unwrap();
        symlink(dotfiles.join("gitconfig"), env.home().join(".gitconfig")).unwrap();
        let found = facts_within(&repo, &env.home()).unwrap().unwrap();
        assert!(found.ignored, "the linked ~/.gitconfig was not read");
    }

    #[test]
    fn p5_sec_03_a_fifo_as_dot_git_commondir_or_config_does_not_block() {
        let env = TestEnv::new();
        // A `.git` file names the git directory: unreadable, the lookup
        // fails.
        let dot_git = env.tmp_dir().join("dot_git");
        fs::create_dir_all(&dot_git).unwrap();
        fs::write(dot_git.join("f"), b"f").unwrap();
        mkfifo(&env, &dot_git.join(".git"));
        let error = facts_within(&dot_git, &env.home()).unwrap_err();
        assert!(error.ends_with(".git: not a regular file"), "{error}");
        // `commondir`, and the configuration of the repository and of the
        // user: each is skipped as an unreadable one is, and the git
        // directory's own `info/exclude` still ignores `f`.
        let repo = repo(&env, "others");
        mkfifo(&env, &repo.join(".git").join("commondir"));
        mkfifo(&env, &repo.join(".git").join("config"));
        mkfifo(&env, &env.home().join(".gitconfig"));
        fs::write(repo.join(".git").join("info").join("exclude"), "f\n").unwrap();
        assert!(facts_within(&repo, &env.home()).unwrap().unwrap().ignored);
    }

    #[test]
    fn p2_qry_04_git_config_is_read_as_git_writes_it() {
        let text = "[core]\n\trepositoryformatversion = 1\n\tignorecase = true\n\
                    \texcludesFile = \"~/ignores\"\n[extensions]\n\tobjectformat = sha256\n";
        assert_eq!(core_value(text, "ignorecase").as_deref(), Some("true"));
        assert_eq!(
            core_value(text, "excludesfile").as_deref(),
            Some("~/ignores")
        );
        assert_eq!(core_value(text, "objectformat"), None);
        let env = TestEnv::new();
        let common = env.tmp_dir().join("git");
        fs::create_dir_all(&common).unwrap();
        fs::write(common.join("config"), text).unwrap();
        let home = env.home();
        let vars = |name: &str| match name {
            "HOME" => Some(OsString::from(&home)),
            _ => None,
        };
        let config = Config::read(&common, &vars);
        assert!(config.sha256 && config.ignore_case);
        assert_eq!(config.excludes_file, Some(home.join("ignores")));
        // Without a setting, git's default global file.
        fs::write(common.join("config"), "[core]\n\tbare = false\n").unwrap();
        let config = Config::read(&common, &vars);
        assert!(!config.sha256 && !config.ignore_case);
        assert_eq!(
            config.excludes_file,
            Some(home.join(".config").join("git").join("ignore"))
        );
    }

    /// What [`Config::read`] makes of `repo` as the repository's
    /// configuration, beside the user's `~/.gitconfig` and
    /// `$XDG_CONFIG_HOME/git/config` where given, in a home of `env`'s.
    fn config_of(env: &TestEnv, repo: &[u8], home: Option<&[u8]>, xdg: Option<&[u8]>) -> Config {
        let common = env.tmp_dir().join("config_of");
        fs::create_dir_all(&common).unwrap();
        fs::write(common.join("config"), repo).unwrap();
        let (home_dir, xdg_dir) = (env.home(), env.xdg_config_home());
        for (file, text) in [
            (home_dir.join(".gitconfig"), home),
            (xdg_dir.join("git").join("config"), xdg),
        ] {
            match text {
                Some(text) => {
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(&file, text).unwrap();
                }
                None => drop(fs::remove_file(&file)),
            }
        }
        let vars = |name: &str| match name {
            "HOME" => Some(OsString::from(&home_dir)),
            "XDG_CONFIG_HOME" => Some(OsString::from(&xdg_dir)),
            _ => None,
        };
        Config::read(&common, &vars)
    }

    /// `core.ignoreCase` as [`Config::read`] reads it from `text`, the
    /// repository's configuration.
    fn ignore_case(env: &TestEnv, text: &str) -> bool {
        config_of(env, text.as_bytes(), None, None).ignore_case
    }

    /// `core.excludesFile` as [`Config::read`] reads it from `text`.
    fn excludes_file(env: &TestEnv, text: &[u8]) -> Option<PathBuf> {
        config_of(env, text, None, None).excludes_file
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p5_core_27_git_config_is_read_as_git_reads_it() {
        use std::os::unix::ffi::OsStrExt;

        let env = TestEnv::new();
        // Each form below, as git 2.98 reads it (`git check-ignore`).
        // Sections: `[core]` in any case, a key on the header's line; a
        // subsection, or its old form, is not `core`.
        for (text, case) in [
            ("[Core]\n\tIgnoreCase = true\n", true),
            ("[CORE]\n\tIGNORECASE = true\n", true),
            ("[core] ignorecase = true\n", true),
            ("[core]ignorecase=true\n", true),
            ("[core \"x\"]\n\tignorecase = true\n", false),
            ("[core \"x\\\"y\"]\n\tignorecase = true\n", false),
            ("[core.x]\n\tignorecase = true\n", false),
            ("[core \"\"]\n\tignorecase = true\n", false),
            // A key before any section is no key of `core`.
            ("ignorecase = true\n[core]\n", false),
            // CRLF line ends, and a byte order mark.
            ("[core]\r\n\tignorecase = true\r\n", true),
            ("\u{feff}[core]\n\tignorecase = true\n", true),
        ] {
            assert_eq!(ignore_case(&env, text), case, "{text:?}");
        }
        // git's booleans: its words in any case, an integer as `strtoimax`
        // reads it with base 0 and a `k`, `m` or `g` suffix (within an
        // `int`), the empty value false and a bare key true.
        for (value, case) in [
            ("true", true),
            ("yes", true),
            ("on", true),
            ("TRUE", true),
            ("Yes", true),
            ("1", true),
            ("2", true),
            ("-1", true),
            ("+1", true),
            ("0x1", true),
            ("0X1", true),
            ("010", true),
            ("07", true),
            ("1k", true),
            ("1K", true),
            ("1m", true),
            ("1g", true),
            ("-2g", true),
            ("\" 1\"", true),
            ("false", false),
            ("no", false),
            ("off", false),
            ("OFF", false),
            ("0", false),
            ("-0", false),
            ("0x0", false),
            ("0k", false),
            ("", false),
            // Comments outside quotes end the value; quotes go; a `\` at
            // a line's end continues it.
            ("yes # a comment", true),
            ("yes ; a comment", true),
            ("yes; a comment", true),
            ("\"yes\"", true),
            ("\"tr\"ue", true),
            ("tr\\\nue", true),
            ("\ttrue\t", true),
        ] {
            let text = format!("[core]\n\tignorecase = {value}\n");
            assert_eq!(ignore_case(&env, &text), case, "{value:?}");
        }
        assert!(ignore_case(&env, "[core]\n\tignorecase\n"), "a bare key");
        // Within one file the last value wins.
        assert!(!ignore_case(
            &env,
            "[core]\n\tignorecase = true\n[core]\n\tignorecase = no\n"
        ));
        // Values: trimmed at both ends, comments outside double quotes cut,
        // quotes removed with what they hold kept, git's escapes read, a
        // continued line joined, and bytes kept as bytes.
        for (text, file) in [
            (
                &b"[core]\n\texcludesFile = /a/b ; the shared one\n"[..],
                &b"/a/b"[..],
            ),
            (b"[core]\n\texcludesFile = /a/b# the shared one\n", b"/a/b"),
            (b"[core]\n\texcludesFile = \"/a;b#c\"\n", b"/a;b#c"),
            (b"[core]\n\texcludesFile = \"/a\\\"q\\\\b\"\n", b"/a\"q\\b"),
            (
                b"[core]\n\texcludesFile = /a\\tb\\nc\\bd\n",
                b"/a\tb\nc\x08d",
            ),
            (b"[core]\n\texcludesFile = /a\\\n/b\n", b"/a/b"),
            (b"[core]\n\texcludesFile =   /a  b  \n", b"/a  b"),
            (b"[core]\n\texcludesFile = \" /a \"\n", b" /a "),
            (b"[core] excludesFile = /a\n", b"/a"),
            (
                "[core]\n\texcludesFile = /caf\u{e9}\n".as_bytes(),
                "/caf\u{e9}".as_bytes(),
            ),
        ] {
            let found = excludes_file(&env, text);
            assert_eq!(
                found.as_deref().map(|p| p.as_os_str().as_bytes()),
                Some(file),
                "{:?}",
                String::from_utf8_lossy(text)
            );
        }
        // `~/` is the home; a relative path is kept for the working tree's
        // top, which `facts` joins.
        let home = env.home();
        assert_eq!(
            excludes_file(&env, b"[core]\n\texcludesFile = ~/ignores # mine\n"),
            Some(home.join("ignores"))
        );
        assert_eq!(
            excludes_file(&env, b"[core]\n\texcludesFile = rel/ignore\n"),
            Some(PathBuf::from("rel/ignore"))
        );
        // Across files: the repository's, then `~/.gitconfig`, then the
        // XDG file, the first of them holding the key winning, as in git,
        // which reads them the other way round and keeps the last.
        let both = |repo: &str, home: &str, xdg: &str| {
            config_of(
                &env,
                repo.as_bytes(),
                Some(home.as_bytes()),
                Some(xdg.as_bytes()),
            )
        };
        let t = "[core]\n\tignorecase = true\n";
        let f = "[core]\n\tignorecase = false\n";
        assert!(both(t, f, f).ignore_case);
        assert!(!both(f, t, t).ignore_case);
        assert!(both("", t, f).ignore_case);
        assert!(!both("", f, t).ignore_case);
        assert!(both("", "", t).ignore_case);
        // The object format, from the repository's configuration alone.
        for (text, sha256) in [
            ("[extensions]\n\tobjectformat = sha256\n", true),
            ("[extensions]\n\tobjectFormat = sha256 # since 2.29\n", true),
            ("[Extensions]\n\tobjectformat = \"sha256\"\n", true),
            ("[extensions] objectformat = sha256\n", true),
            ("[extensions]\n\tobjectformat = sha1\n", false),
            ("[extensions \"x\"]\n\tobjectformat = sha256\n", false),
        ] {
            let config = config_of(&env, text.as_bytes(), None, None);
            assert_eq!(config.sha256, sha256, "{text:?}");
        }
        let users = "[extensions]\n\tobjectformat = sha256\n";
        assert!(!config_of(&env, b"", Some(users.as_bytes()), None).sha256);
    }

    /// The facts of `rel` below `repo`, its home `home`.
    fn facts_of(
        repo: &Path,
        rel: impl AsRef<Path>,
        is_dir: bool,
        home: &Path,
    ) -> Result<Option<GitFacts>, String> {
        let home = home.to_owned();
        let vars = move |name: &str| (name == "HOME").then(|| OsString::from(&home));
        facts(&repo.join(rel), is_dir, vars)
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p5_core_27_a_value_git_refuses_fails_the_lookup() {
        let env = TestEnv::new();
        let home = env.home();
        let gitconfig = home.join(".gitconfig");
        // Each a value `git check-ignore` refuses (git 2.98 exits 128), the
        // key the failure names, and where the value is: the repository's
        // configuration, or the user's beside a good one in the
        // repository's, which git refuses all the same.
        let cases: [(&str, &str, &str, bool); 11] = [
            (
                "maybe",
                "[core]\n\tignorecase = maybe\n",
                "core.ignoreCase",
                false,
            ),
            (
                "08",
                "[core]\n\tignorecase = 08\n",
                "core.ignoreCase",
                false,
            ),
            (
                "past an int",
                "[core]\n\tignorecase = 2g\n",
                "core.ignoreCase",
                false,
            ),
            (
                "junk",
                "[core]\n\tignorecase = 1x\n",
                "core.ignoreCase",
                false,
            ),
            (
                "maybe, then true",
                "[core]\n\tignorecase = maybe\n\tignorecase = true\n",
                "core.ignoreCase",
                false,
            ),
            (
                "bare",
                "[core]\n\texcludesFile\n",
                "core.excludesFile",
                false,
            ),
            (
                "precompose",
                "[core]\n\tprecomposeUnicode = maybe\n",
                "core.precomposeUnicode",
                false,
            ),
            (
                "object format",
                "[extensions]\n\tobjectFormat = SHA256\n",
                "extensions.objectFormat",
                false,
            ),
            (
                "bare object format",
                "[extensions]\n\tobjectFormat\n",
                "extensions.objectFormat",
                false,
            ),
            (
                "the user's",
                "[core]\n\tignorecase = maybe\n",
                "core.ignoreCase",
                true,
            ),
            (
                "the user's bare",
                "[core]\n\texcludesFile\n",
                "core.excludesFile",
                true,
            ),
        ];
        for (name, text, key, users) in cases {
            let repo = repo(&env, &name.replace([' ', ',', '\''], "_"));
            let (file, repos) = if users {
                (
                    gitconfig.clone(),
                    "[core]\n\tignorecase = true\n\texcludesFile = /x\n",
                )
            } else {
                (repo.join(".git").join("config"), text)
            };
            fs::write(repo.join(".git").join("config"), repos).unwrap();
            if users {
                fs::write(&gitconfig, text).unwrap();
            }
            let error = facts_of(&repo, "f", false, &home).unwrap_err();
            let _ = fs::remove_file(&gitconfig);
            let why = error.strip_prefix(&format!("{}: ", file.display()));
            assert!(why.is_some_and(|why| why.contains(key)), "{name}: {error}");
            // The value is never named.
            for value in ["maybe", "08", "2g", "1x", "SHA256"] {
                assert!(
                    why.is_some_and(|why| !why.contains(value)),
                    "{name}: {error}"
                );
            }
        }
        // A file git cannot read as configuration fails the lookup too, by
        // its line.
        for (name, text, line) in [
            (
                "bare key, then a comment",
                "[core]\n\tignorecase # yes\n",
                2,
            ),
            (
                "unclosed section",
                "[core]\n[core\n\tignorecase = true\n",
                2,
            ),
            ("space before the name", "[ core ]\n", 1),
            ("a key from a digit", "[core]\n\n\t1gnorecase = true\n", 3),
            ("unknown escape", "[core]\n\texcludesFile = /a\\q\n", 2),
            ("unclosed quote", "[core]\n\texcludesFile = \"/a\n", 2),
            ("empty section", "[]\n", 1),
            ("a NUL", "[core]\n\tbare = false\n\0", 3),
        ] {
            let repo = repo(&env, &name.replace([' ', ','], "_"));
            fs::write(repo.join(".git").join("config"), text).unwrap();
            let error = facts_of(&repo, "f", false, &home).unwrap_err();
            let config = repo.join(".git").join("config");
            assert!(
                error.starts_with(&format!("{}: ", config.display()))
                    && error.contains(&format!("line {line} ")),
                "{name}: {error}"
            );
        }
        // What git does not read is not refused: another key, a subsection,
        // and the object format in the user's configuration.
        let repo = repo(&env, "unread");
        fs::write(
            repo.join(".git").join("config"),
            "[core]\n\tfilemode = maybe\n[core \"x\"]\n\tignorecase = maybe\n",
        )
        .unwrap();
        fs::write(&gitconfig, "[extensions]\n\tobjectformat = md5\n").unwrap();
        let found = facts_of(&repo, "f", false, &home);
        let _ = fs::remove_file(&gitconfig);
        assert!(found.unwrap().is_some());
    }

    #[test]
    fn p5_core_27_a_relative_excludes_file_is_read_from_the_working_tree() {
        // git reads a relative `core.excludesFile` from the top of the
        // working tree, wherever it runs; this test runs elsewhere.
        let env = TestEnv::new();
        let repo = repo(&env, "relative");
        fs::create_dir_all(repo.join("sub")).unwrap();
        fs::write(repo.join("sub").join("g"), b"g").unwrap();
        fs::write(repo.join("rel-ignore"), "f\ng\n").unwrap();
        fs::write(
            repo.join(".git").join("config"),
            "[core]\n\texcludesFile = rel-ignore ; at the top\n",
        )
        .unwrap();
        assert_ne!(std::env::current_dir().unwrap(), repo);
        let home = env.home();
        assert!(facts_of(&repo, "f", false, &home).unwrap().unwrap().ignored);
        assert!(
            facts_of(&repo, "sub/g", false, &home)
                .unwrap()
                .unwrap()
                .ignored
        );
    }

    /// An index of version 2 listing `paths`, as bytes, then `extensions`
    /// and a checksum of zeros.
    fn index_of(paths: &[&[u8]], extensions: &[u8]) -> Vec<u8> {
        let mut bytes = header(2, paths.len());
        for path in paths {
            let start = bytes.len();
            let flags = u16::try_from(path.len().min(0xfff)).unwrap();
            bytes.extend(fixed(20, flags));
            bytes.extend(*path);
            let len = bytes.len() - start;
            bytes.resize(start + ((len + 8) & !7), 0);
        }
        bytes.extend(extensions);
        bytes.extend([0u8; 20]);
        bytes
    }

    #[test]
    fn p5_core_27_names_match_as_git_precomposes_them() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        // git on macOS keeps names composed in the index, as its own
        // `core.precomposeUnicode` composes what it reads from the disk
        // (iconv's UTF-8-MAC); the disk may hold them decomposed.
        let env = TestEnv::new();
        let home = env.home();
        let repo = repo(&env, "composed");
        let entries: [&[u8]; 6] = [
            "caf\u{e9}.txt".as_bytes(),
            "dir\u{e9}/a.txt".as_bytes(),
            // A singleton stays as it is: full NFC would make it U+00C5.
            "\u{212b}.txt".as_bytes(),
            "\u{d55c}.txt".as_bytes(),
            // Composites later than Unicode 3.2 stay decomposed in git.
            "\u{1b05}\u{1b35}.txt".as_bytes(),
            // Not UTF-8: bytes.
            b"\xffe\xcc\x81.bin",
        ];
        fs::write(repo.join(".git").join("index"), index_of(&entries, &[])).unwrap();
        fs::write(repo.join(".gitignore"), "ign\u{e9}.log\n").unwrap();
        // A nested ignore file, under a directory whose name is decomposed
        // on the disk: its patterns are relative to the composed name.
        let dir = repo.join("dire\u{301}");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".gitignore"), "x.log\n").unwrap();
        let facts = |rel: &[u8], is_dir: bool| {
            facts_of(&repo, OsStr::from_bytes(rel), is_dir, &home)
                .unwrap()
                .unwrap()
        };
        let config = repo.join(".git").join("config");
        fs::write(&config, "[core]\n\tprecomposeUnicode = true\n").unwrap();
        for (rel, is_dir) in [
            ("cafe\u{301}.txt", false),
            ("caf\u{e9}.txt", false),
            ("dire\u{301}", true),
            ("dire\u{301}/a.txt", false),
            ("\u{212b}.txt", false),
            ("\u{1112}\u{1161}\u{11ab}.txt", false),
            ("\u{1b05}\u{1b35}.txt", false),
        ] {
            assert!(facts(rel.as_bytes(), is_dir).tracked_inside, "{rel:?}");
        }
        assert!(facts(b"\xffe\xcc\x81.bin", false).tracked_inside);
        assert!(!facts("\u{c5}.txt".as_bytes(), false).tracked_inside);
        assert!(facts("igne\u{301}.log".as_bytes(), false).ignored);
        assert!(facts("dire\u{301}/x.log".as_bytes(), false).ignored);
        // Where the key is unset or false, bytes are compared, as git does.
        for text in ["", "[core]\n\tprecomposeUnicode = false\n"] {
            fs::write(&config, text).unwrap();
            assert!(!facts("cafe\u{301}.txt".as_bytes(), false).tracked_inside);
            assert!(!facts("dire\u{301}".as_bytes(), true).tracked_inside);
            assert!(!facts("igne\u{301}.log".as_bytes(), false).ignored);
            assert!(facts("dire\u{301}/x.log".as_bytes(), false).ignored);
            assert!(facts("caf\u{e9}.txt".as_bytes(), false).tracked_inside);
        }
    }

    #[test]
    fn p5_core_27_below_a_sparse_entry_nothing_reads_tracked() {
        // A cone-mode sparse index of git's: `b/` is one entry, standing for
        // the files git checked out of `b` before, none of which it lists.
        let env = TestEnv::new();
        let home = env.home();
        let repo = repo(&env, "sparse");
        let sdir = b"sdir\0\0\0\0";
        let index = index_of(&[b"a/one.txt", b"b/"], sdir);
        fs::write(repo.join(".git").join("index"), index).unwrap();
        let tracked = |rel: &str, is_dir: bool| {
            facts_of(&repo, rel, is_dir, &home)
                .unwrap()
                .unwrap()
                .tracked_inside
        };
        // The entry itself and what holds it hold tracked files.
        assert!(tracked("", true));
        assert!(tracked("b", true));
        assert!(tracked("a/one.txt", false));
        // Below it, nothing reads as tracked: git's own answer would need
        // the tree the entry names.
        for (rel, is_dir) in [
            ("b/two.txt", false),
            ("b/untracked.txt", false),
            ("b/new", true),
            ("b/new/untracked.txt", false),
        ] {
            assert!(!tracked(rel, is_dir), "{rel}");
        }
        assert!(!tracked("c", true));
    }

    #[test]
    fn p5_core_27_a_gitignore_that_is_a_directory_adds_nothing() {
        // git reads a directory named `.gitignore` as no patterns, and the
        // other ignore files as ever (`sub/.gitignore:1:f`).
        let env = TestEnv::new();
        let home = env.home();
        let repo = repo(&env, "folder");
        fs::create_dir_all(repo.join(".gitignore")).unwrap();
        fs::create_dir_all(repo.join("sub")).unwrap();
        fs::write(repo.join("sub").join(".gitignore"), "f\n").unwrap();
        fs::write(repo.join("sub").join("f"), b"f").unwrap();
        let shell = facts_of(&repo, "sub/f", false, &home).unwrap().unwrap();
        assert!(shell.ignored);
        // Through descriptors, as in a tool call, alike.
        let checked = crate::live::checked(|| facts_of(&repo, "sub/f", false, &home));
        assert_eq!(checked.unwrap().unwrap(), shell);
        // The asked directory's own `.gitignore`, a directory, alike.
        fs::create_dir_all(repo.join("sub").join("deeper").join(".gitignore")).unwrap();
        assert!(
            facts_of(&repo, "sub/deeper", true, &home)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn p5_core_27_an_exclude_file_that_is_a_directory_fails_the_lookup() {
        // git 2.98 and 2.43 exit 128 for each ("cannot use ... as an exclude
        // file"); a `.gitignore` that is a directory adds nothing (above).
        let env = TestEnv::new();
        let home = env.home();
        let gitconfig = home.join(".gitconfig");
        let default = home.join(".config").join("git").join("ignore");
        let why = "it is a directory, which git cannot use as an exclude file";
        for (name, config, users, dir) in [
            (
                "tilde_slash",
                "",
                "[core]\n\texcludesFile = ~/xd\n",
                "home/xd",
            ),
            ("tilde", "", "[core]\n\texcludesFile = ~\n", "home"),
            ("default", "", "", "home/.config/git/ignore"),
            ("info", "", "", "repo/.git/info/exclude"),
            ("relative", "[core]\n\texcludesFile = sub\n", "", "repo/sub"),
        ] {
            let repo = repo(&env, name);
            fs::write(repo.join(".git").join("config"), config).unwrap();
            fs::write(&gitconfig, users).unwrap();
            let dir = match dir.split_once('/') {
                Some(("home", rest)) => home.join(rest),
                Some((_, rest)) => repo.join(rest),
                None => home.clone(),
            };
            fs::create_dir_all(&dir).unwrap();
            let error = facts_of(&repo, "f", false, &home).unwrap_err();
            assert_eq!(error, format!("{}: {why}", dir.display()), "{name}");
            // In a tool call, by its role.
            let role = if name == "info" {
                "info/exclude"
            } else {
                "the excludes file"
            };
            let checked = crate::live::checked(|| facts_of(&repo, "f", false, &home));
            assert_eq!(checked.unwrap_err(), format!("{role}: {why}"), "{name}");
            if dir.starts_with(&default) || dir.starts_with(home.join("xd")) {
                fs::remove_dir(&dir).unwrap();
            }
        }
        // A value git refuses is named first: git refuses it when it reads
        // the configuration, before it opens the excludes file.
        let repo = repo(&env, "refused_first");
        fs::create_dir_all(home.join("xd")).unwrap();
        fs::write(&gitconfig, "[core]\n\tignorecase = maybe\n").unwrap();
        fs::write(
            repo.join(".git").join("config"),
            "[core]\n\texcludesFile = ~/xd\n",
        )
        .unwrap();
        let error = facts_of(&repo, "f", false, &home).unwrap_err();
        assert_eq!(
            error,
            format!(
                "{}: git refuses its core.ignoreCase setting",
                gitconfig.display()
            )
        );
        let _ = fs::remove_file(&gitconfig);
    }

    #[test]
    fn p5_core_27_another_users_home_fails_the_lookup() {
        // git reads `~name` from that user's home, and exits 128 for a user
        // that does not exist ("failed to expand user dir"), even where a
        // later file names another excludes file; explain looks up no user.
        let env = TestEnv::new();
        let home = env.home();
        let gitconfig = home.join(".gitconfig");
        let why = "core.excludesFile names another user's home (~name), \
                   which explain does not look up";
        for (name, users, repos) in [
            ("unknown", "~duscope-no-such-user-27/x", ""),
            ("unknown_alone", "~duscope-no-such-user-27", ""),
            ("root", "~root/x", ""),
            ("overridden", "~duscope-no-such-user-27/x", "/x"),
        ] {
            let repo = repo(&env, name);
            fs::write(&gitconfig, format!("[core]\n\texcludesFile = {users}\n")).unwrap();
            let repos = if repos.is_empty() {
                String::new()
            } else {
                format!("[core]\n\texcludesFile = {repos}\n")
            };
            fs::write(repo.join(".git").join("config"), repos).unwrap();
            let error = facts_of(&repo, "f", false, &home).unwrap_err();
            assert_eq!(error, format!("{}: {why}", gitconfig.display()), "{name}");
        }
        let _ = fs::remove_file(&gitconfig);
        // `~` and `~/` without a home: git fails to expand them too.
        let repo = repo(&env, "homeless");
        let config = repo.join(".git").join("config");
        for value in ["~", "~/x"] {
            fs::write(&config, format!("[core]\n\texcludesFile = {value}\n")).unwrap();
            let error = facts(&repo.join("f"), false, |_| None).unwrap_err();
            assert_eq!(
                error,
                format!(
                    "{}: git refuses its core.excludesFile setting",
                    config.display()
                ),
                "{value}"
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p5_core_27_a_line_git_cannot_parse_is_named_before_a_refused_value() {
        // Which failure git 2.98 and 2.43 name: they parse the user's files
        // first, then the repository's for its format (an object format
        // refused or a line not parsed, whichever comes first), and only
        // then read the values, the user's files first.
        let env = TestEnv::new();
        let common = env.tmp_dir().join("config_of").join("config");
        let gitconfig = env.home().join(".gitconfig");
        let xdg = env.xdg_config_home().join("git").join("config");
        let maybe = "[core]\n\tignorecase = maybe\n";
        let broken = "[core\n";
        let sha512 = "[extensions]\n\tobjectformat = sha512\n";
        let line = |n: usize| format!("line {n} is not in git's configuration syntax");
        let refused = |key: &str| format!("git refuses its {key} setting");
        // Each the repository's, `~/.gitconfig` and the XDG file, the file
        // named and why.
        let cases: [(&str, &str, &str, &str, &Path, String); 13] = [
            (
                "a value, then a line, in one file",
                "",
                "[core]\n\tignorecase = maybe\n\tbad line here\n",
                "",
                &gitconfig,
                line(3),
            ),
            (
                "the XDG value, ~/.gitconfig's line",
                "",
                broken,
                maybe,
                &gitconfig,
                line(1),
            ),
            (
                "the XDG line, ~/.gitconfig's value",
                "",
                maybe,
                broken,
                &xdg,
                line(1),
            ),
            (
                "~/.gitconfig's value, the repository's line",
                "[core]\n\tbare = false\n[core\n",
                maybe,
                "",
                &common,
                line(3),
            ),
            (
                "~/.gitconfig's line, the repository's value",
                maybe,
                broken,
                "",
                &gitconfig,
                line(1),
            ),
            (
                "the XDG line, ~/.gitconfig's other user",
                "",
                "[core]\n\texcludesFile = ~nobody-here/x\n",
                broken,
                &xdg,
                line(1),
            ),
            ("both lines", broken, broken, "", &gitconfig, line(1)),
            (
                "the format, then a line",
                "[extensions]\n\tobjectformat = sha512\n[core\n",
                "",
                "",
                &common,
                refused("extensions.objectFormat"),
            ),
            (
                "a line, then the format",
                "[core\n[extensions]\n\tobjectformat = sha512\n",
                "",
                "",
                &common,
                line(1),
            ),
            (
                "~/.gitconfig's line, the format",
                sha512,
                broken,
                "",
                &gitconfig,
                line(1),
            ),
            (
                "the XDG line, the format",
                sha512,
                "",
                broken,
                &xdg,
                line(1),
            ),
            (
                "~/.gitconfig's value, the format",
                sha512,
                maybe,
                "",
                &common,
                refused("extensions.objectFormat"),
            ),
            (
                "the XDG value, ~/.gitconfig's value",
                "",
                "[core]\n\texcludesFile\n",
                maybe,
                &xdg,
                refused("core.ignoreCase"),
            ),
        ];
        for (name, repo, home, xdg_text, file, why) in cases {
            let some = |text: &'static str| (!text.is_empty()).then_some(text.as_bytes());
            let config = config_of(&env, repo.as_bytes(), some(home), some(xdg_text));
            assert_eq!(
                config.refused,
                Some(format!("{}: {why}", file.display())),
                "{name}"
            );
        }
        // An object format git refuses is refused where a later line names
        // one it reads, as git stops at the first.
        let config = config_of(
            &env,
            b"[extensions]\n\tobjectformat = sha512\n\tobjectformat = sha1\n",
            None,
            None,
        );
        assert_eq!(
            config.refused,
            Some(format!(
                "{}: {}",
                common.display(),
                refused("extensions.objectFormat")
            ))
        );
    }
}
