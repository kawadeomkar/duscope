//! What a scan leaves out: paths matching the `--exclude` globs, paths a
//! gitignore-syntax file ignores (`--ignore-from`, through `gix-ignore`),
//! and cache directories (`--exclude-caches`). An excluded directory is
//! listed but not entered ([`Skip::Excluded`], [`Skip::ExcludedCache`]); an
//! excluded file is left out of the listing.
//!
//! Globs and ignore patterns are matched against an entry's path relative to
//! the root, `/`-separated (`src/main.rs`); a link followed under
//! `--follow-symlinks` keeps the path it was reached by. A glob given ending
//! in `/` leaves out directories only ([`WalkOptions::dirs_only`]): a link
//! is not one, and a link followed is matched as what it leads to.
//!
//! A cache directory is one whose name a [`CacheRule`] matches while its
//! parent's listing holds one of the rule's markers, or one holding a valid
//! `CACHEDIR.TAG`: a regular file whose first 43 bytes are the tag's
//! signature. Those 43 bytes are the only file contents the scanner reads,
//! and only in a directory the walk would otherwise enter (never a mount it
//! skips).
//!
//! A gitignore-syntax pattern holds at most [`STAR_STARS`] `**`, its line at
//! most [`LINE_BYTES`] bytes, and no class member `[:` that opens no named
//! class ([`refused_line`]), and the patterns are matched one at a time, the
//! stop read before each ([`deciding`]), here as in `explain`'s git lookup
//! (P5-SEC-08).

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use gix_ignore::glob::pattern::Case;
use gix_ignore::glob::wildmatch::Mode;
use gix_ignore::search::Match;

/// The most `**` a gitignore-syntax pattern may hold, counted as gix-glob's
/// wildmatch reads them ([`refused_line`]). Each one may double what a match
/// costs: where a `**` may match no directory, wildmatch tries the rest of
/// the pattern both ways, and the second way again after a first that could
/// not match. One match of a pattern holding k of them costs up to about
/// 2^k times the path's length, times the cost of the pattern's other parts.
/// At 8, one match of a directory path of 2,048 one-byte names takes up to
/// about 7 ms on arm64 macOS (an 18-core Mac) and 25 ms on `x86_64` Linux (a
/// 6-vCPU VM, whose times varied by up to 1.8 times with its host's load),
/// over the short shapes measured, of 32 to 36 bytes, with case folding and
/// without; a pattern of 26 ran a tool call to its 30 s deadline over 64
/// levels, and one of 34 had not ended minutes later. Real ignore files hold
/// one or two.
pub const STAR_STARS: usize = 8;

/// How many runs of `*` in `pattern`, a pattern's text as gix-ignore parses
/// it, wildmatch reads as `**`, a run that may match `/`: two or more that
/// start the pattern or follow a `/`, and end it or come before a `/` (or
/// before `\/`). Any other run stays within a component, where wildmatch
/// matches it as one `*`. Wildmatch tells them apart by the bytes around
/// them; a class holding a malformed `[:` makes it read the rest of the
/// pattern at other offsets, so in a pattern holding `[:` every run of two
/// or more counts.
fn star_stars(pattern: &[u8]) -> usize {
    let every = pattern.windows(2).any(|pair| pair == b"[:");
    let (mut count, mut at) = (0, 0);
    while at < pattern.len() {
        if pattern[at] != b'*' {
            at += 1;
            continue;
        }
        let start = at;
        while pattern.get(at) == Some(&b'*') {
            at += 1;
        }
        let leads = start == 0 || pattern[start - 1] == b'/';
        let ends = match pattern.get(at) {
            None | Some(b'/') => true,
            Some(b'\\') => pattern.get(at + 1) == Some(&b'/'),
            Some(_) => false,
        };
        if at - start >= 2 && (every || (leads && ends)) {
            count += 1;
        }
    }
    count
}

/// The most bytes a gitignore-syntax line holding a pattern may hold, its
/// line ending not counted: 4,096, the most a tool call may name. One match
/// costs in proportion to the pattern's length as well as to 2^k
/// ([`STAR_STARS`]): wildmatch reads each member of a class each time it
/// tries it. At 8 `**` and 4,096 bytes, one match of a directory path of
/// 2,048 one-byte names takes up to about 2 s on arm64 macOS and 8 s on
/// `x86_64` Linux, on the hosts of [`STAR_STARS`], for the costliest lines
/// found, in a search of about a million shapes and a timing of each kind of
/// class member with case folding and without (a class of ranges costs the
/// most folded); one holding a `[:` that opens no class, now refused, took
/// 6.3 s and 10.5 s; a line of 800 KB had taken 21 s and 58 s.
pub const LINE_BYTES: usize = 4096;

/// Whether gix-glob's wildmatch, reading `pattern` (a pattern's text as
/// gix-ignore parses it), may come to a class member `[` followed by `:`
/// that opens no named class (`[:alpha:]`): one whose next `]` comes at once
/// (`[[:]`) or after a byte other than `:` (`[a[:digit]]`). Wildmatch then
/// reads the rest of the pattern again from offsets that double each time,
/// so that one try of the class reads up to about 12 times its length, and
/// it answers otherwise than git, which reads such a `[` as a member.
///
/// The pattern is read as wildmatch reads it: outside a class a `\` takes
/// the next byte and a `[` opens a class, whose first member, after a `!`
/// or `^`, no `]` ends; in a class a `\` takes the next byte, a named class
/// is read to its `]`, and a `-` after a member that may begin a range takes
/// the next byte as the range's end, unread as a member (`[a-[:]` holds no
/// such `[:`). An escaped member begins a range unless it is the byte the
/// class is tried against, so both readings are followed. Each offset is
/// read at most once in each of four ways, whatever the pattern.
fn opens_no_class(pattern: &[u8]) -> bool {
    /// Where wildmatch may be in the pattern.
    #[derive(Clone, Copy)]
    enum At {
        /// Outside any class.
        Outside(usize),
        /// At a class's member: whether a `-` there begins a range, and
        /// whether it is the class's first member.
        Member {
            at: usize,
            ranges: bool,
            first: bool,
        },
    }
    // The next `]` at or after each offset.
    let mut closes = vec![None; pattern.len() + 1];
    for at in (0..pattern.len()).rev() {
        closes[at] = if pattern[at] == b']' {
            Some(at)
        } else {
            closes[at + 1]
        };
    }
    let mut seen = vec![0_u8; pattern.len() + 1];
    let mut todo = vec![At::Outside(0)];
    while let Some(state) = todo.pop() {
        let (at, way) = match state {
            At::Outside(at) => (at, 1),
            At::Member { at, first, ranges } => match (first, ranges) {
                (true, _) => (at, 2),
                (false, true) => (at, 4),
                (false, false) => (at, 8),
            },
        };
        // A `\` that ends the pattern leads one past its end.
        let Some(ways) = seen.get_mut(at) else {
            continue;
        };
        if *ways & way != 0 {
            continue;
        }
        *ways |= way;
        // Past the end wildmatch reads no more: a class never closed fails
        // the match.
        let Some(&byte) = pattern.get(at) else {
            continue;
        };
        let member = |at, ranges| At::Member {
            at,
            ranges,
            first: false,
        };
        match state {
            At::Outside(_) => todo.push(match byte {
                b'\\' => At::Outside(at + 2),
                b'[' => {
                    let negated = matches!(pattern.get(at + 1), Some(b'!' | b'^'));
                    At::Member {
                        at: at + 1 + usize::from(negated),
                        ranges: false,
                        first: true,
                    }
                }
                _ => At::Outside(at + 1),
            }),
            At::Member { first: false, .. } if byte == b']' => todo.push(At::Outside(at + 1)),
            At::Member { ranges, .. } => match byte {
                b'\\' => {
                    if let Some(&escaped) = pattern.get(at + 1) {
                        todo.push(member(at + 2, ranges));
                        todo.push(member(at + 2, escaped != 0));
                    }
                }
                b'-' if ranges && pattern.get(at + 1).is_some_and(|&end| end != b']') => {
                    let next = if pattern[at + 1] == b'\\' {
                        at + 3
                    } else {
                        at + 2
                    };
                    if next <= pattern.len() {
                        todo.push(member(next, false));
                    }
                }
                b'[' if pattern.get(at + 1) == Some(&b':') => {
                    let Some(end) = closes[at + 2] else {
                        continue;
                    };
                    if end - at < 3 || pattern[end - 1] != b':' {
                        return true;
                    }
                    todo.push(member(end + 1, false));
                }
                // A NUL byte begins no range: wildmatch keeps 0 for none.
                _ => todo.push(member(at + 1, byte != 0)),
            },
        }
    }
    false
}

/// What a refused gitignore-syntax line holds too much of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Past {
    /// More than [`STAR_STARS`] `**`.
    StarStars,
    /// More than [`LINE_BYTES`] bytes.
    LineBytes,
    /// A `[:` that opens no named class (`opens_no_class`).
    NoClass,
}

/// A gitignore-syntax line holding a pattern past a cap, on `line` of its
/// text (from 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusedLine {
    /// The pattern's line.
    pub line: usize,
    /// The cap it passes.
    pub past: Past,
}

impl fmt::Display for RefusedLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.past {
            Past::StarStars => write!(
                f,
                "line {}: the pattern holds more than {STAR_STARS} `**`",
                self.line
            ),
            Past::LineBytes => write!(
                f,
                "line {}: the pattern is longer than {LINE_BYTES} bytes",
                self.line
            ),
            Past::NoClass => write!(
                f,
                "line {}: the pattern holds a `[:` that opens no character class",
                self.line
            ),
        }
    }
}

/// Whether each pattern of `text`, gitignore-syntax lines as gix-ignore
/// parses them (a `$` line precious under `precious`), lies on a line of at
/// most [`LINE_BYTES`] bytes, holds at most [`STAR_STARS`] `**`, and holds
/// no class member `[:` that opens no named class, as gix-glob's wildmatch
/// reads its classes. A line is counted as written, a negation's `!`, an
/// escape's `\` and the blanks gix-ignore trims included; comments and blank
/// lines hold no pattern.
///
/// # Errors
///
/// [`RefusedLine`] of the first that does not.
pub fn refused_line(text: &[u8], precious: bool) -> Result<(), RefusedLine> {
    // The lines as gix-ignore numbers and reads them: each ends at a `\n`,
    // which, with a `\r` before it, is not counted (a `\r` that ends the
    // text is), past a UTF-8 byte-order mark (another mark, which
    // gix-ignore also drops, is counted in the first line's bytes).
    let body = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(text);
    let mut lines = body.split_inclusive(|&b| b == b'\n').enumerate();
    for (pattern, line, _) in gix_ignore::parse(text, precious) {
        let bytes = lines
            .by_ref()
            .find(|(at, _)| at + 1 == line)
            .map_or(0, |(_, raw)| {
                let ending = raw
                    .strip_suffix(b"\r\n")
                    .or_else(|| raw.strip_suffix(b"\n"));
                ending.unwrap_or(raw).len()
            });
        let past = if bytes > LINE_BYTES {
            Past::LineBytes
        } else if star_stars(&pattern.text) > STAR_STARS {
            Past::StarStars
        } else if opens_no_class(&pattern.text) {
            Past::NoClass
        } else {
            continue;
        };
        return Err(RefusedLine { line, past });
    }
    Ok(())
}

/// [`deciding`] was told to stop before it decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped;

/// The pattern of `search` that decides whether `rel`, a path relative to
/// the root or the repository, is ignored, as gix-ignore's
/// `Search::pattern_matching_relative_path` finds it: the last pattern that
/// matches it, of the last list holding one. `stopped` is asked before each
/// pattern is tried, so that a stopped walk or tool call waits for one
/// pattern's match at most, never a whole file's.
///
/// # Errors
///
/// [`Stopped`] once `stopped` says so.
pub fn deciding<'s>(
    search: &'s gix_ignore::Search,
    rel: &[u8],
    is_dir: Option<bool>,
    case: Case,
    stopped: &dyn Fn() -> bool,
) -> Result<Option<Match<'s>>, Stopped> {
    let basename = rel.iter().rposition(|&b| b == b'/').map(|at| at + 1);
    for list in search.patterns.iter().rev() {
        let Some((rel, basename)) =
            list.strip_base_handle_recompute_basename_pos(rel.into(), basename, case)
        else {
            continue;
        };
        for mapping in list.patterns.iter().rev() {
            if stopped() {
                return Err(Stopped);
            }
            let pattern = &mapping.pattern;
            if pattern.matches_repo_relative_path(
                rel,
                basename,
                is_dir,
                case,
                Mode::NO_MATCH_SLASH_LITERAL,
            ) {
                return Ok(Some(Match {
                    pattern,
                    source: list.source.as_deref(),
                    kind: mapping.value,
                    sequence_number: mapping.sequence_number,
                }));
            }
        }
    }
    Ok(None)
}

use crate::glob::Matcher;
use crate::{CacheRule, Entry, Kind, NameRef, Skip, WalkOptions};

/// Gitignore-syntax patterns (`--ignore-from`), matched against paths
/// relative to the scan root. The last pattern that matches decides, and a
/// negated one (`!keep.log`) keeps the path.
#[derive(Debug, Clone, Default)]
pub struct IgnoreRules {
    search: gix_ignore::Search,
}

impl IgnoreRules {
    /// No patterns.
    pub fn new() -> IgnoreRules {
        IgnoreRules::default()
    }

    /// Adds the patterns of one file: `text` is its contents, `source` its
    /// path. Patterns of a later file win over an earlier one's.
    ///
    /// # Errors
    ///
    /// Of kind `InvalidInput`, naming the line, when a pattern's line is
    /// longer than [`LINE_BYTES`], it holds more than [`STAR_STARS`] `**`,
    /// or it holds a `[:` that opens no class ([`refused_line`]); the file
    /// adds nothing.
    pub fn add(&mut self, text: &[u8], source: impl Into<PathBuf>) -> io::Result<()> {
        refused_line(text, false)
            .map_err(|refused| io::Error::new(io::ErrorKind::InvalidInput, refused.to_string()))?;
        self.search.add_patterns_buffer(
            text,
            source,
            None,
            gix_ignore::search::Ignore {
                support_precious: false,
            },
        )
    }

    /// Whether there are no patterns.
    pub fn is_empty(&self) -> bool {
        self.search
            .patterns
            .iter()
            .all(|list| list.patterns.is_empty())
    }

    /// Whether `rel`, a path relative to the root, is ignored.
    pub fn ignores(&self, rel: &[u8], is_dir: bool) -> bool {
        self.ignores_or_stops(rel, is_dir, &|| false)
    }

    /// Whether `rel` is ignored, or `stopped` said to stop before a pattern
    /// was tried: a stopped walk leaves every path out.
    pub(crate) fn ignores_or_stops(
        &self,
        rel: &[u8],
        is_dir: bool,
        stopped: &dyn Fn() -> bool,
    ) -> bool {
        match deciding(&self.search, rel, Some(is_dir), Case::Sensitive, stopped) {
            Ok(found) => found.is_some_and(|m| !m.pattern.is_negative()),
            Err(Stopped) => true,
        }
    }
}

/// A walk's exclusions, with the cache rules' names compiled once.
pub(crate) struct Excludes<'a> {
    opts: &'a WalkOptions,
    /// Whether a glob leaves out directories only
    /// ([`WalkOptions::dirs_only`]).
    dirs_only: bool,
    /// Each cache rule's name and markers.
    caches: Vec<(&'a Matcher, Vec<NameRef>)>,
}

impl<'a> Excludes<'a> {
    /// The exclusions `opts` asks for; `None` when it asks for none.
    pub(crate) fn new(opts: &'a WalkOptions) -> Option<Excludes<'a>> {
        let asked =
            !opts.excludes.is_empty() || !opts.ignore.is_empty() || !opts.exclude_caches.is_empty();
        asked.then(|| Excludes {
            opts,
            dirs_only: opts.dirs_only.contains(&true),
            caches: opts
                .exclude_caches
                .iter()
                .map(|rule: &CacheRule| {
                    let markers = rule.markers.iter().map(|m| NameRef::from(m.as_os_str()));
                    (&rule.name, markers.collect())
                })
                .collect(),
        })
    }

    /// Whether the cache rules need the listing of each directory.
    pub(crate) fn wants_listing(&self) -> bool {
        !self.caches.is_empty()
    }

    /// Whether matching needs each entry's path relative to the root: there
    /// are globs or ignore rules.
    pub(crate) fn wants_rel(&self) -> bool {
        !self.opts.excludes.is_empty() || !self.opts.ignore.is_empty()
    }

    /// Whether a glob or an ignore rule matches `rel`, a path relative to
    /// the root; `is_dir` is `None` for an entry of unknown kind, which
    /// matches a rule for either. Once the walk is cancelled, every path,
    /// unmatched: the walk ends cancelled, and one directory's entries, each
    /// matched by a set that has no lazy DFA in a tool call, could take
    /// minutes past the call's stop (P5-SEC-08). The stop is read again
    /// after the globs, and before each ignore pattern ([`deciding`]).
    pub(crate) fn matches(&self, rel: &[u8], is_dir: Option<bool>) -> bool {
        let ignore = &self.opts.ignore;
        let stopped = || self.opts.cancel.load(Ordering::Relaxed);
        stopped()
            || self.globbed(rel, is_dir, &stopped)
            || match is_dir {
                Some(is_dir) => ignore.ignores_or_stops(rel, is_dir, &stopped),
                None => {
                    ignore.ignores_or_stops(rel, false, &stopped)
                        || ignore.ignores_or_stops(rel, true, &stopped)
                }
            }
    }

    /// Whether a glob leaves out `rel`, of the kind `is_dir` gives: a glob
    /// that leaves out directories only (`build/`) leaves out no entry
    /// known not to be one, and an entry of unknown kind is tried as both,
    /// so that any glob matching it does. Which globs match is asked only
    /// of an entry known not to be a directory that some glob matches, and
    /// only where a glob leaves out directories only; a walk stopped by then
    /// leaves the entry out unasked, so that a stop waits for one match.
    fn globbed(&self, rel: &[u8], is_dir: Option<bool>, stopped: &dyn Fn() -> bool) -> bool {
        let globs = &self.opts.excludes;
        if !globs.is_match(rel) {
            return false;
        }
        if is_dir != Some(false) || !self.dirs_only {
            return true;
        }
        let marks = &self.opts.dirs_only;
        stopped()
            || globs
                .matching(rel)
                .into_iter()
                .any(|number| marks.get(number) != Some(&true))
    }

    /// Why `entry`, at `rel` below the root, is left out by what can be
    /// told without reading anything, if it is. `listing` is every name its
    /// directory listed, for the cache rules' markers. A directory the walk
    /// would enter is then a cache if it holds a `CACHEDIR.TAG`, which the
    /// walk asks of the provider
    /// ([`Provider::cachedir_tag`](crate::Provider::cachedir_tag)).
    pub(crate) fn excluded(
        &self,
        rel: &[u8],
        entry: &Entry,
        listing: Option<&HashSet<NameRef>>,
    ) -> Option<Skip> {
        let is_dir = entry.kind == Kind::Dir;
        let known = entry.kind != Kind::Unknown;
        if self.wants_rel() && self.matches(rel, known.then_some(is_dir)) {
            return Some(Skip::Excluded);
        }
        let marked = is_dir
            && self.caches.iter().any(|(name, markers)| {
                name.is_match(entry.name.as_bytes())
                    && listing.is_some_and(|names| markers.iter().any(|m| names.contains(m)))
            });
        marked.then_some(Skip::ExcludedCache)
    }

    /// Whether a directory's `CACHEDIR.TAG` decides that it is a cache:
    /// under `--exclude-caches`.
    pub(crate) fn wants_tags(&self) -> bool {
        !self.opts.exclude_caches.is_empty()
    }

    /// Whether one of `names` may be a cache by its name, so the cache
    /// rules need the directory's listing for its markers; when none is,
    /// the listing is never collected.
    pub(crate) fn may_mark<'n>(&self, mut names: impl Iterator<Item = &'n NameRef>) -> bool {
        !self.caches.is_empty()
            && names.any(|name| {
                self.caches
                    .iter()
                    .any(|(glob, _)| glob.is_match(name.as_bytes()))
            })
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use gix_ignore::glob::pattern::Case;

    use super::{
        Excludes, IgnoreRules, LINE_BYTES, Past, RefusedLine, STAR_STARS, Stopped, deciding,
        opens_no_class, refused_line, star_stars,
    };
    use crate::glob::{Limits, Set};
    use crate::{Entry, Kind, MemProvider, NameRef, Provider, Skip, WalkOptions};

    /// P5-SEC-08: a gitignore-syntax pattern holds at most 8 `**`, counted
    /// as wildmatch reads them: a run of two or more `*` that may match `/`.
    /// A run within a component is matched as one `*` and is not counted,
    /// unless the pattern holds `[:`, after which wildmatch may read the
    /// bytes around a run at other offsets.
    #[test]
    fn p5_sec_08_a_pattern_holds_at_most_8_star_stars_as_wildmatch_reads_them() {
        assert_eq!(STAR_STARS, 8);
        for (pattern, count) in [
            ("**", 1),
            ("**/a", 1),
            ("a/**", 1),
            ("a/**/b", 1),
            ("a/***/b", 1),
            ("**/**", 2),
            ("a/**\\/b", 1),
            ("a**b", 0),
            ("**.log", 0),
            ("a/b**/c", 0),
            ("a/**b/c", 0),
            ("a/\\**/b", 0),
            ("a/*/b", 0),
            ("[[:alpha:]]/a**b", 1),
            ("[[:x]**a**b", 2),
        ] {
            assert_eq!(star_stars(pattern.as_bytes()), count, "{pattern}");
        }
        // Counted in the pattern gix-ignore parses: past a leading `!`, a
        // `$` only where it marks a precious one, a leading or trailing `/`.
        let eight = "a/**/".repeat(8);
        let nine = "a/**/".repeat(9);
        for (text, precious, refused) in [
            (format!("{eight}b\n"), false, None),
            (format!("# {nine}\n\n{eight}b\n!{nine}b\n"), false, Some(4)),
            (format!("/{nine}\n"), false, Some(1)),
            (format!("$**/{eight}b\n"), false, None),
            (format!("$**/{eight}b\n"), true, Some(1)),
            (format!("{}\n", "a**b".repeat(40)), false, None),
            (format!("{eight}b\r\nx/**/{eight}b\r\n"), false, Some(2)),
        ] {
            let found = refused_line(text.as_bytes(), precious).err();
            let past = Past::StarStars;
            assert_eq!(
                found,
                refused.map(|line| RefusedLine { line, past }),
                "{text:?}"
            );
            let mut rules = IgnoreRules::new();
            let added = rules.add(text.as_bytes(), "rules");
            if precious {
                continue;
            }
            match refused {
                Some(line) => {
                    let e = added.unwrap_err();
                    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
                    assert_eq!(
                        e.to_string(),
                        format!("line {line}: the pattern holds more than 8 `**`")
                    );
                    assert!(rules.is_empty(), "{text:?}");
                }
                None => added.unwrap(),
            }
        }
    }

    /// P5-SEC-08: a line holding a pattern holds at most 4,096 bytes, its
    /// line ending not counted, as written: a negation's `!`, an escape's
    /// `\` and the blanks gix-ignore trims count. Comments and blank lines
    /// hold no pattern; a line starting `\#` holds one.
    #[test]
    fn p5_sec_08_a_pattern_line_holds_at_most_4096_bytes_as_gix_ignore_reads_it() {
        assert_eq!(LINE_BYTES, 4096);
        let a = |n: usize| "a".repeat(n);
        let max = LINE_BYTES;
        let long = |line| {
            Some(RefusedLine {
                line,
                past: Past::LineBytes,
            })
        };
        let nine = "a/**/".repeat(9);
        for (text, precious, expected) in [
            (format!("{}\n", a(max)), false, None),
            (format!("{}\n", a(max + 1)), false, long(1)),
            (a(max + 1), false, long(1)),
            (format!("x\n{}\r\n", a(max)), false, None),
            (format!("x\r\n{}\r\n", a(max + 1)), false, long(2)),
            (format!("x\n{}\r", a(max - 1)), false, None),
            (format!("x\n{}\r", a(max)), false, long(2)),
            (format!("\u{feff}{}\n", a(max)), false, None),
            (format!("!{}\n", a(max - 1)), false, None),
            (format!("x\n!{}\n", a(max)), false, long(2)),
            (format!("\\#{}\n", a(max - 2)), false, None),
            (format!("\\#{}\n", a(max)), false, long(1)),
            (
                format!("# {}\n\n{}\n{}\n", a(10 * max), " ".repeat(2 * max), a(max)),
                false,
                None,
            ),
            (
                format!("# {}\n\n{}\n", a(10 * max), a(max + 1)),
                false,
                long(3),
            ),
            (format!("{}{}\n", a(max - 8), " ".repeat(9)), false, long(1)),
            (format!("{}{}\n", a(max - 8), " ".repeat(8)), false, None),
            (format!("{}\\ \n", a(max - 2)), false, None),
            (format!("{}\\ \\ \n", a(max - 2)), false, long(1)),
            (format!("${}\n", a(max)), true, long(1)),
            (format!("${}\n", a(max - 1)), true, None),
            (format!("{}\n{nine}\n", a(max + 1)), false, long(1)),
            (
                format!("{nine}\n{}\n", a(max + 1)),
                false,
                Some(RefusedLine {
                    line: 1,
                    past: Past::StarStars,
                }),
            ),
        ] {
            let found = refused_line(text.as_bytes(), precious).err();
            assert_eq!(found, expected, "{}", text.len());
            if precious {
                continue;
            }
            let mut rules = IgnoreRules::new();
            let added = rules.add(text.as_bytes(), "rules");
            match expected {
                Some(refused) => {
                    let e = added.unwrap_err();
                    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
                    assert_eq!(e.to_string(), refused.to_string());
                    assert!(rules.is_empty());
                }
                None => added.unwrap(),
            }
        }
        let refused = RefusedLine {
            line: 3,
            past: Past::LineBytes,
        };
        assert_eq!(
            refused.to_string(),
            "line 3: the pattern is longer than 4096 bytes"
        );
        // At the cap, the line still matches.
        let mut rules = IgnoreRules::new();
        rules
            .add(format!("[{}]/\n", "b".repeat(max - 3)).as_bytes(), "rules")
            .unwrap();
        assert!(rules.ignores(b"x/b", true));
        assert!(!rules.ignores(b"x/c", true));
    }

    /// P5-SEC-08: a pattern holding, in a class, a `[:` that opens no named
    /// class is refused: wildmatch read the rest of the pattern again from
    /// doubling offsets, and a 4,096-byte line of 8 `**` with such classes
    /// took 2.5 to 3.6 times as long as the costliest line without one; and it
    /// answered otherwise than git (`[a[:]` did not match `:`). The pattern
    /// is read as wildmatch reads it: a range's end is no member, and an
    /// escaped member may or may not begin a range. Named classes, and
    /// ranges ending in `[`, still match.
    #[test]
    fn p5_sec_08_a_bracket_colon_that_opens_no_class_is_refused() {
        for (pattern, refused) in [
            ("[[:alpha:]]", false),
            ("[![:digit:][:space:]]x", false),
            ("a[:alpha:]b", false),
            ("[:]", false),
            ("*[:a]*", false),
            ("\\[:]", false),
            ("[\\[:]", false),
            ("[[:", false),
            ("a[[:b", false),
            ("[]", false),
            ("[!]", false),
            ("[]]", false),
            ("[\\]", false),
            ("a\\", false),
            ("[a]\\", false),
            ("[a\\", false),
            ("[a-[:]", false),
            ("[A-[:]x", false),
            ("[a-\\[:]", false),
            ("[--[:]", false),
            ("[[:]", true),
            ("[a[:]", true),
            ("x[[:]y", true),
            ("[![:]", true),
            ("[^[:]", true),
            ("[][:]]", true),
            ("[!][:]", true),
            ("[[:b]", true),
            ("[[:alpha]", true),
            ("[[:alpha:][:x]", true),
            ("[[:alpha:]][[:]", true),
            ("[\\a-[:]", true),
            ("[a-b-[:]", true),
            ("[[:alpha:]-[:]", true),
            ("[a-[:x:][:a[:]]", true),
            ("[\\a-[:x:][:a[:]]", true),
        ] {
            assert_eq!(opens_no_class(pattern.as_bytes()), refused, "{pattern}");
        }
        let mut chain = vec![b'c'; LINE_BYTES - 32];
        let mut at = 2;
        while at <= 1024 {
            chain[at - 2..at].copy_from_slice(b"[:");
            at *= 2;
        }
        let line = format!(
            "x\n{}*[!{}]x/b\n",
            "**/".repeat(STAR_STARS),
            String::from_utf8(chain).unwrap()
        );
        assert!(line.len() - 3 <= LINE_BYTES);
        let refused = RefusedLine {
            line: 2,
            past: Past::NoClass,
        };
        assert_eq!(refused_line(line.as_bytes(), true), Err(refused));
        assert_eq!(
            refused.to_string(),
            "line 2: the pattern holds a `[:` that opens no character class"
        );
        let mut rules = IgnoreRules::new();
        let e = rules.add(line.as_bytes(), "rules").unwrap_err();
        assert_eq!(e.to_string(), refused.to_string());
        assert!(rules.is_empty());
        // A range ends at `[` (`a-[`), so that the class closes at `:x:]`
        // and the next one's `[:]` opens no class, which sends wildmatch
        // back over the line from doubling offsets, each `[:` read to the
        // `]` at its end. Read with range ends as members, each `[:` here
        // opens a named class, and the line, accepted, took up to twice as
        // long as the costliest accepted line (over 16 names of 255 bytes).
        let mut body = vec![b'c'; LINE_BYTES - 31];
        body[..14].copy_from_slice(b"[a-[:x:][:a[:]");
        let mut at = 22;
        while 2 * at + 2 <= body.len() {
            body[at..at + 2].copy_from_slice(b"[:");
            at *= 2;
        }
        let line = format!(
            "x\n{}*{}:]]x/b\n",
            "**/".repeat(STAR_STARS),
            String::from_utf8(body).unwrap()
        );
        assert_eq!(line.len() - 3, LINE_BYTES);
        assert_eq!(refused_line(line.as_bytes(), true), Err(refused));
        let mut rules = IgnoreRules::new();
        rules.add(b"[[:digit:]]/\n[A-[:]/\n", "rules").unwrap();
        for (name, ignored) in [
            ("7", true),
            ("Q", true),
            (":", true),
            ("[", true),
            ("x", false),
        ] {
            assert_eq!(rules.ignores(name.as_bytes(), true), ignored, "{name}");
        }
    }

    /// P5-SEC-08: what decides a path is what gix-ignore's search finds:
    /// the last pattern that matches, of the last list holding one, within
    /// each list's base, with or without case.
    #[test]
    fn p5_sec_08_ignore_patterns_one_at_a_time_decide_as_gix_ignore_does() {
        let root = Path::new("/r");
        let parse = gix_ignore::search::Ignore {
            support_precious: true,
        };
        let mut search = gix_ignore::Search::default();
        let files: [(&[u8], &str, Option<&Path>); 3] = [
            (b"*.log\n!keep.log\n$*.pre\nbuild/\n", "/excludes", None),
            (
                b"/top\ndocs/*.tmp\n**/deep/**\n!x.pre\n",
                "/r/.gitignore",
                Some(root),
            ),
            (
                b"*.LOG\n!a.log\nsub*\n/anchored\n",
                "/r/a/.gitignore",
                Some(root),
            ),
        ];
        for (text, source, base) in files {
            search
                .add_patterns_buffer(text, Path::new(source), base, parse)
                .unwrap();
        }
        let paths: [&[u8]; 16] = [
            b"a.log",
            b"keep.log",
            b"a/a.log",
            b"a/b.log",
            b"a/B.LOG",
            b"b/B.LOG",
            b"build",
            b"x/build",
            b"top",
            b"x/top",
            b"docs/y.tmp",
            b"q/deep/z",
            b"a/x.pre",
            b"y.pre",
            b"a/sub1",
            b"a/anchored",
        ];
        for case in [Case::Sensitive, Case::Fold] {
            for path in paths {
                for is_dir in [None, Some(false), Some(true)] {
                    let gix = search.pattern_matching_relative_path(path.into(), is_dir, case);
                    let ours = deciding(&search, path, is_dir, case, &|| false).unwrap();
                    assert_eq!(ours, gix, "{} {is_dir:?} {case:?}", path.escape_ascii());
                }
            }
        }
        assert_eq!(
            deciding(&search, b"a.log", None, Case::Sensitive, &|| true),
            Err(Stopped)
        );
    }

    /// P5-SEC-08: the walk reads its stop before each ignore pattern, the
    /// first one after its globs, so a stopped walk waits for one
    /// pattern's match at most: 2,000 patterns at the cap over a path of
    /// 512 names took about a second from a release build, twenty from a
    /// debug one, and a stopped walk left out the path being matched.
    #[test]
    fn p5_sec_08_a_stopped_walk_tries_no_more_ignore_patterns() {
        let line = format!("{}b/\n", "a/**/".repeat(STAR_STARS));
        let mut ignore = IgnoreRules::new();
        ignore
            .add(line.repeat(2_000).as_bytes(), "excludes")
            .unwrap();
        let opts = WalkOptions {
            ignore,
            ..WalkOptions::default()
        };
        let excludes = Excludes::new(&opts).unwrap();
        let rel = vec!["a"; 512].join("/");
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                opts.cancel.store(true, Ordering::Relaxed);
            });
            let started = Instant::now();
            assert!(excludes.matches(rel.as_bytes(), None));
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "{:?}",
                started.elapsed()
            );
        });
    }

    /// P5-SEC-08: a stopped walk matches no more of its globs or ignore
    /// rules: every entry it has yet to adopt is left out at once, where
    /// one directory of many entries, each matched by a set without its
    /// lazy DFA, could take minutes past a tool call's stop.
    #[test]
    fn p5_sec_08_a_stopped_walk_matches_no_more_of_its_excludes() {
        let glob = globset::Glob::new("*.log").unwrap();
        let mut ignore = IgnoreRules::new();
        ignore.add(b"build/\n", "excludes").unwrap();
        let opts = WalkOptions {
            excludes: Set::new([&glob], Limits::Call).unwrap(),
            ignore,
            ..WalkOptions::default()
        };
        let excludes = Excludes::new(&opts).unwrap();
        let answers = || {
            (
                excludes.matches(b"a.log", Some(false)),
                excludes.matches(b"build", Some(true)),
                excludes.matches(b"src/main.rs", Some(false)),
                excludes.matches(b"src", None),
            )
        };
        assert_eq!(answers(), (true, true, false, false));
        opts.cancel.store(true, Ordering::Relaxed);
        assert_eq!(answers(), (true, true, true, true));
    }

    /// P5-CLI-06: a glob given ending in `/` leaves out directories only:
    /// an entry known not to be one is kept unless a glob not so marked
    /// matches it too, and one of unknown kind is left out, as a directory
    /// would be. A glob with no mark leaves out every kind. Sets matched by
    /// a regex and by their globs' extensions answer alike, within a
    /// shell's limits and a call's; and which globs match is asked of a
    /// path some glob matches, with the answer of the question that
    /// first asks whether any does.
    #[test]
    fn p5_cli_06_a_glob_ending_in_a_slash_leaves_out_directories_only() {
        // Each path with its kind (`None`: unknown), and whether it is left
        // out.
        type Cases<'c> = &'c [(&'c str, Option<bool>, bool)];
        let glob = |g: &str| {
            globset::GlobBuilder::new(g)
                .literal_separator(true)
                .build()
                .unwrap()
        };
        let sets: [(&[&str], &[bool], Cases<'_>); 4] = [
            (
                &["**/build", "**/*.tmp", "**/b*", "top"],
                &[true, false, true, true],
                &[
                    ("build", Some(true), true),
                    ("build", Some(false), false),
                    ("build", None, true),
                    ("src/build", Some(true), true),
                    ("src/build", Some(false), false),
                    ("a.tmp", Some(false), true),
                    ("a.tmp", Some(true), true),
                    // A directories-only glob and one of every kind.
                    ("b.tmp", Some(false), true),
                    ("bin", Some(false), false),
                    ("bin", Some(true), true),
                    ("top", Some(false), false),
                    ("top", None, true),
                    ("x/top", Some(true), false),
                    ("other", Some(true), false),
                    ("other", None, false),
                ],
            ),
            // Matched by the extensions alone.
            (
                &["**/*.d", "**/*.log"],
                &[true, false],
                &[
                    ("a.d", Some(false), false),
                    ("a.d", Some(true), true),
                    ("x/a.d", None, true),
                    ("a.log", Some(false), true),
                    ("a.log", Some(true), true),
                    ("a.rs", None, false),
                ],
            ),
            // A glob past the marks leaves out every kind.
            (
                &["**/a", "**/b"],
                &[true],
                &[("a", Some(false), false), ("b", Some(false), true)],
            ),
            (&["**/a"], &[], &[("a", Some(false), true)]),
        ];
        for limits in [Limits::Shell, Limits::Call] {
            for (globs, marks, cases) in sets {
                let globs: Vec<globset::Glob> = globs.iter().map(|g| glob(g)).collect();
                let opts = WalkOptions {
                    excludes: Set::new(&globs, limits).unwrap(),
                    dirs_only: marks.to_vec(),
                    ..WalkOptions::default()
                };
                let excludes = Excludes::new(&opts).unwrap();
                for &(path, is_dir, left_out) in cases {
                    let why = format!("{path} {is_dir:?} {marks:?} {limits:?}");
                    assert_eq!(excludes.matches(path.as_bytes(), is_dir), left_out, "{why}");
                    let set = &opts.excludes;
                    if set.is_match(path) {
                        assert_eq!(set.matching(path), set.matches(path), "{why}");
                    }
                }
                // A stopped walk leaves out every path, unmatched.
                opts.cancel.store(true, Ordering::Relaxed);
                for &(path, is_dir, _) in cases {
                    assert!(excludes.matches(path.as_bytes(), is_dir), "{path}");
                }
            }
        }
    }

    /// P5-WALK-18: the walk asks of an entry whose kind is not known, one of
    /// a file type the system names and duscope does not, as of a file and as
    /// of a directory: `build/`, a glob or a line of an ignore file, leaves
    /// it out as it does a directory, and no regular file of that name.
    #[test]
    fn p5_walk_18_an_entry_of_unknown_kind_is_tried_as_both() {
        let glob = WalkOptions {
            excludes: Set::new(&[globset::Glob::new("**/build").unwrap()], Limits::Shell).unwrap(),
            dirs_only: vec![true],
            ..WalkOptions::default()
        };
        let mut ignore = IgnoreRules::new();
        ignore.add(b"build/\n", "rules").unwrap();
        let ignore = WalkOptions {
            ignore,
            ..WalkOptions::default()
        };
        let tree = MemProvider::new("/t");
        let root = tree
            .root(tree.root_path(), &WalkOptions::default())
            .unwrap();
        for (rule, opts) in [("a glob", glob), ("an ignore rule", ignore)] {
            let excludes = Excludes::new(&opts).unwrap();
            for (name, kind, left_out) in [
                ("build", Kind::Unknown, true),
                ("build", Kind::Dir, true),
                ("build", Kind::File, false),
                ("other", Kind::Unknown, false),
            ] {
                let entry = Entry {
                    name: NameRef::from(OsStr::new(name)),
                    kind,
                    ..root.clone()
                };
                assert_eq!(
                    excludes.excluded(name.as_bytes(), &entry, None),
                    left_out.then_some(Skip::Excluded),
                    "{rule}, {name}, {kind:?}"
                );
            }
        }
    }

    #[test]
    fn p1_walk_09_ignore_rules_honour_negations_and_anchors() {
        let mut rules = IgnoreRules::new();
        assert!(rules.is_empty());
        rules
            .add(b"*.log\n!keep.log\n/build/\ndocs/*.tmp\n", "first")
            .unwrap();
        assert!(!rules.is_empty());
        assert!(rules.ignores(b"a.log", false));
        assert!(rules.ignores(b"deep/b.log", false));
        assert!(!rules.ignores(b"keep.log", false));
        assert!(!rules.ignores(b"deep/keep.log", false));
        // A trailing slash matches directories only; a leading one anchors.
        assert!(rules.ignores(b"build", true));
        assert!(!rules.ignores(b"build", false));
        assert!(!rules.ignores(b"src/build", true));
        assert!(rules.ignores(b"docs/x.tmp", false));
        assert!(!rules.ignores(b"other/docs/x.tmp", false));
        // A later file wins.
        rules.add(b"!a.log\n", "second").unwrap();
        assert!(!rules.ignores(b"a.log", false));
    }
}
