//! Globs compiled so that matching them holds a bounded amount of memory
//! (P5-SEC-08): every glob duscope matches, the walker's excludes and cache
//! names, the rule tables' directory and cache names, and the list verbs'
//! `--glob` and `--exclude`.
//!
//! globset parses a glob and writes its regex; the regex crate compiles it
//! here, a glob on its own as well as many together, as a [`RegexSet`]. A
//! `RegexSet` reports every glob that matches (regex-automata's
//! `MatchKind::All`), for which regex builds no bounded backtracker and no
//! one-pass DFA, and it keeps no capture slots: it is searched by its lazy
//! DFA, else by the `PikeVM`, whose cache holds a few words for each
//! automaton state. Whether any glob matches is asked through
//! [`RegexSet::is_match`], which stops at the first match; which globs
//! match, through [`RegexSet::matches`]. globset itself compiled a glob
//! matched on its own, and each glob of a set ending in a literal extension
//! (`x*.rs`), to a regex whose lazy DFA filled up to 10 MiB for each thread
//! matching it, and its sets kept two capture slots a glob for each
//! automaton state once their lazy DFA gave up: a classes table, a caches
//! table or one tool call's arguments could so make one call hold tens of
//! gigabytes.
//!
//! A set whose every glob matches a literal extension, and only that
//! (`*.log`, `**/*.rs`), is matched by the extension instead, with no regex:
//! globset matches such a set so, and a regex took up to twice its time.
//!
//! What may a regex hold is set by its [`Limits`]: the size of its automata
//! (it has two, forward and reverse, each held to the limit by regex's own
//! count), past which it is an error, never a panic; and its lazy DFA's
//! cache, for each thread matching it at once. A glob whose DFA does not fit
//! is matched without it, more slowly. What a glob matches does not change:
//! the same answers as globset's, byte for byte.
//!
//! A glob whose braces nest more than [`BRACE_DEPTH`] deep is refused before
//! globset parses it ([`nesting`]), from a shell as in a call: globset builds,
//! clones, writes and drops the glob by recursion, one call for each level,
//! before any limit applies, so a few thousand levels overflowed a thread's
//! stack and aborted duscope.

use globset::Glob;
use regex::bytes::{RegexSet, RegexSetBuilder};

/// The most a glob's automata may take from a shell, each of the two:
/// regex's default and globset's limit, so that the globs it took are still
/// taken.
pub const NFA_BYTES: usize = 10 << 20;

/// The most a glob's automata may take in an MCP tool call, each of the
/// two: the largest of the vendored tables' globs takes 544 bytes, a long
/// real one (`**/*.{jpg,jpeg,png,…}`, 16 extensions) 3 KiB.
pub const CALL_NFA_BYTES: usize = 16 << 10;

/// The most a set's automata may take in an MCP tool call, each of the two:
/// what 64 KiB of real globs takes, about 62 bytes for each byte of glob.
pub const CALL_SET_NFA_BYTES: usize = 4 << 20;

/// The lazy DFA's cache of a glob matched on its own, for each thread
/// matching it at once: a real glob's whole DFA fits in a few KiB. Past it,
/// the cache is cleared and refilled, or matching goes on without it.
pub const DFA_BYTES: usize = 32 << 10;

/// The lazy DFA's cache of a set, for each thread matching it at once: a
/// dozen real globs together fit, where 32 KiB made them ten to a hundred
/// times slower.
pub const SET_DFA_BYTES: usize = 256 << 10;

/// The deepest a glob's braces may nest. globset parses them into a tree
/// that it writes as a regex, clones and drops by recursion, one call deep
/// for each level and before any limit applies, so a glob of a few thousand
/// nested `{` overflows a thread's stack. A regex nests at most 250 deep
/// (regex-syntax's limit, which counts each group, alternation,
/// concatenation, repetition and class), and a brace is up to three levels
/// of it: its group, its alternation, and the branch the next brace sits in
/// (`{a,x{...}}`). The whole glob is one level more, and what the innermost
/// brace holds up to four (a `**/`): 1 + 3 × 80 + 4 = 245, so every glob
/// within this depth compiles, and one refused for its nesting says so,
/// never that it cannot be matched. The deepest shapes found stop compiling
/// at 82 braces.
pub const BRACE_DEPTH: usize = 80;

/// From a shell, what a regex's lazy DFA may hold besides its cache, for
/// each byte of the regex. The lazy DFA is built only if its cache holds its
/// least, about 27 bytes for each automaton state, and a state takes at
/// least a byte of regex: with a fixed cache, a set of more than about 500
/// short globs (fewer, the longer their regexes) would be matched without
/// it, a thousand times more slowly.
const DFA_BYTES_PER_REGEX_BYTE: usize = 64;

/// What the regexes of globs may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Limits {
    /// A shell's: automata of [`NFA_BYTES`] each, and a lazy DFA of
    /// [`DFA_BYTES`] for a glob or [`SET_DFA_BYTES`] for a set, and 64
    /// bytes more for each byte of the regex, so that a large set of real
    /// globs keeps its lazy DFA.
    #[default]
    Shell,
    /// An MCP tool call's: automata of [`CALL_NFA_BYTES`] each for a glob
    /// and [`CALL_SET_NFA_BYTES`] for a set, and a lazy DFA of [`DFA_BYTES`]
    /// for a glob and [`SET_DFA_BYTES`] for a set. A set of more than about
    /// 500 short globs, fewer the longer their regexes, is matched without
    /// its lazy DFA.
    Call,
}

impl Limits {
    /// A tool call's limits when `call` holds, else a shell's.
    pub fn of(call: bool) -> Limits {
        if call { Limits::Call } else { Limits::Shell }
    }

    /// The size limit of the automata of a glob, or of a set.
    fn nfa(self, set: bool) -> usize {
        match (self, set) {
            (Limits::Shell, _) => NFA_BYTES,
            (Limits::Call, false) => CALL_NFA_BYTES,
            (Limits::Call, true) => CALL_SET_NFA_BYTES,
        }
    }

    /// The lazy DFA's cache of a glob, or of a set, whose regexes hold
    /// `regex` bytes.
    fn dfa(self, set: bool, regex: usize) -> usize {
        let base = if set { SET_DFA_BYTES } else { DFA_BYTES };
        match self {
            Limits::Shell => base.saturating_add(regex.saturating_mul(DFA_BYTES_PER_REGEX_BYTE)),
            Limits::Call => base,
        }
    }
}

/// Why a glob, or a set of globs, cannot be matched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GlobError {
    /// A glob's automata would pass their size limit.
    #[error("the glob compiles to more than {0} bytes, the most one may take")]
    TooLarge(usize),
    /// A set's automata would pass their size limit.
    #[error("the globs compile to more than {0} bytes together, the most a set may take")]
    SetTooLarge(usize),
    /// A glob's braces nest deeper than [`BRACE_DEPTH`].
    #[error("the glob nests braces more than {0} deep")]
    TooDeep(usize),
    /// The regex globset wrote is not one regex compiles: none seen of a
    /// glob within [`BRACE_DEPTH`]. The regex is not quoted: it may be long.
    #[error("the glob cannot be matched")]
    Unmatchable,
}

/// Whether `glob`'s braces nest at most [`BRACE_DEPTH`] deep, as globset's
/// parser reads them: `\` escapes the next character (as it does on every
/// platform duscope builds for), and a class holds no brace. To be asked
/// before globset parses the glob, which recurses as deep as they nest.
///
/// # Errors
///
/// [`GlobError::TooDeep`] when they nest deeper.
pub fn nesting(glob: &str) -> Result<(), GlobError> {
    let mut chars = glob.chars();
    let mut depth = 0_usize;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            // A class: past a `!` or `^`, and a `]` first, to the next `]`,
            // with no escape. globset refuses a class left open, and reads
            // everything after its `[` as the class.
            '[' => {
                if matches!(chars.clone().next(), Some('!' | '^')) {
                    chars.next();
                }
                let mut first = true;
                loop {
                    match chars.next() {
                        None => return Ok(()),
                        Some(']') if !first => break,
                        Some(_) => first = false,
                    }
                }
            }
            '{' => {
                depth += 1;
                if depth > BRACE_DEPTH {
                    return Err(GlobError::TooDeep(BRACE_DEPTH));
                }
            }
            // globset refuses a `}` that closes nothing.
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

/// `regexes` compiled together, as a set's or a glob's, within `limits`.
fn compile(regexes: &[&str], set: bool, limits: Limits) -> Result<RegexSet, GlobError> {
    let limit = limits.nfa(set);
    let bytes = regexes.iter().map(|regex| regex.len()).sum();
    RegexSetBuilder::new(regexes)
        .dot_matches_new_line(true)
        .size_limit(limit)
        .dfa_size_limit(limits.dfa(set, bytes))
        .build()
        .map_err(|e| match e {
            regex::Error::CompiledTooBig(_) if set => GlobError::SetTooLarge(limit),
            regex::Error::CompiledTooBig(_) => GlobError::TooLarge(limit),
            _ => GlobError::Unmatchable,
        })
}

/// One glob, matched on its own.
#[derive(Debug, Clone)]
pub struct Matcher {
    glob: Glob,
    re: RegexSet,
}

impl Matcher {
    /// The matcher of `glob`, within `limits`.
    ///
    /// # Errors
    ///
    /// [`GlobError::TooLarge`] when its automata would pass the limit.
    pub fn new(glob: Glob, limits: Limits) -> Result<Matcher, GlobError> {
        let re = compile(&[glob.regex()], false, limits)?;
        Ok(Matcher { glob, re })
    }

    /// The glob.
    pub fn glob(&self) -> &Glob {
        &self.glob
    }

    /// Whether the glob matches `text`, a path or a name as bytes.
    pub fn is_match(&self, text: impl AsRef<[u8]>) -> bool {
        self.re.is_match(text.as_ref())
    }
}

/// The extension a glob's regex matches, when it matches exactly the texts
/// that end in `.` and that extension: what globset writes for `*.ext` (with
/// a `*` that may match `/`) and for `**/*.ext`, not case-insensitive, of an
/// extension of ASCII letters, digits and `_`. A text ends so exactly when
/// what follows its last `.` is the extension, which holds no `.`.
fn extension(regex: &str) -> Option<&[u8]> {
    const PREFIXES: [&str; 3] = [
        r"(?-u)^(?:/?|.*/)[^/]*\.",
        r"(?-u)^(?:/?|.*/).*\.",
        r"(?-u)^.*\.",
    ];
    let ext = PREFIXES
        .iter()
        .find_map(|prefix| regex.strip_prefix(prefix))?
        .strip_suffix('$')?
        .as_bytes();
    let literal = ext.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_');
    (!ext.is_empty() && literal).then_some(ext)
}

/// How a set is matched.
#[derive(Debug, Clone)]
enum Engine {
    /// Its globs' regexes, together.
    Regex(RegexSet),
    /// Each glob's extension and its number, sorted: a set whose every glob
    /// matches its extension and only that (see [`extension`]).
    Extensions(Vec<(Box<[u8]>, usize)>),
}

impl Engine {
    /// The extensions of `exts` that `text` ends in, after a `.`.
    fn ending<'a>(exts: &'a [(Box<[u8]>, usize)], text: &[u8]) -> &'a [(Box<[u8]>, usize)] {
        let Some(dot) = text.iter().rposition(|&b| b == b'.') else {
            return &[];
        };
        let ext = &text[dot + 1..];
        let start = exts.partition_point(|(e, _)| &**e < ext);
        let len = exts[start..]
            .iter()
            .take_while(|(e, _)| &**e == ext)
            .count();
        &exts[start..start + len]
    }
}

/// Globs matched together, as one regex, or by their extensions.
#[derive(Debug, Clone, Default)]
pub struct Set {
    globs: Vec<Glob>,
    /// `None` when there are no globs.
    engine: Option<Engine>,
}

impl Set {
    /// The set of `globs`, numbered in order, within `limits`.
    ///
    /// # Errors
    ///
    /// [`GlobError::SetTooLarge`] when its automata would pass the limit.
    pub fn new<'a>(
        globs: impl IntoIterator<Item = &'a Glob>,
        limits: Limits,
    ) -> Result<Set, GlobError> {
        let globs: Vec<Glob> = globs.into_iter().cloned().collect();
        if globs.is_empty() {
            return Ok(Set::default());
        }
        let regexes: Vec<&str> = globs.iter().map(Glob::regex).collect();
        let exts: Option<Vec<(Box<[u8]>, usize)>> = regexes
            .iter()
            .enumerate()
            .map(|(number, regex)| extension(regex).map(|ext| (Box::from(ext), number)))
            .collect();
        let engine = match exts {
            Some(mut exts) => {
                exts.sort_unstable();
                Engine::Extensions(exts)
            }
            None => Engine::Regex(compile(&regexes, true, limits)?),
        };
        Ok(Set {
            globs,
            engine: Some(engine),
        })
    }

    /// No globs: matches nothing.
    pub fn empty() -> Set {
        Set::default()
    }

    /// Whether the set holds no glob.
    pub fn is_empty(&self) -> bool {
        self.engine.is_none()
    }

    /// Whether the set is matched by its globs' extensions.
    #[cfg(test)]
    fn by_extension(&self) -> bool {
        matches!(self.engine, Some(Engine::Extensions(_)))
    }

    /// The globs, in order.
    pub fn globs(&self) -> &[Glob] {
        &self.globs
    }

    /// Whether any glob matches `text`, a path or a name as bytes.
    pub fn is_match(&self, text: impl AsRef<[u8]>) -> bool {
        match &self.engine {
            Some(Engine::Regex(re)) => re.is_match(text.as_ref()),
            Some(Engine::Extensions(exts)) => !Engine::ending(exts, text.as_ref()).is_empty(),
            None => false,
        }
    }

    /// The numbers of the globs that match `text`, in order.
    pub fn matches(&self, text: impl AsRef<[u8]>) -> Vec<usize> {
        let text = text.as_ref();
        match &self.engine {
            // Most names match no glob, and asking whether any does is
            // cheaper than asking which.
            Some(Engine::Regex(re)) if !re.is_match(text) => Vec::new(),
            _ => self.matching(text),
        }
    }

    /// [`matches`](Self::matches), asked without first asking whether any
    /// glob matches: for a `text` that [`is_match`](Self::is_match) has
    /// already said one does, so that it is read once more, not twice.
    pub fn matching(&self, text: impl AsRef<[u8]>) -> Vec<usize> {
        let text = text.as_ref();
        match &self.engine {
            Some(Engine::Regex(re)) => re.matches(text).into_iter().collect(),
            // Sorted by extension, then by number.
            Some(Engine::Extensions(exts)) => Engine::ending(exts, text)
                .iter()
                .map(|&(_, number)| number)
                .collect(),
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use globset::{GlobBuilder, GlobSetBuilder};

    use super::{
        BRACE_DEPTH, CALL_NFA_BYTES, CALL_SET_NFA_BYTES, Glob, GlobError, Limits, Matcher,
        NFA_BYTES, Set, nesting,
    };

    /// The same answers as globset's own matchers, over globs of each
    /// strategy globset picks (a literal, a basename, an extension, a
    /// prefix, a suffix, a required extension and a regex), with
    /// `literal_separator` on and off, and names of each kind: invalid
    /// UTF-8, non-ASCII, a newline.
    #[test]
    fn p5_sec_08_a_bounded_glob_matches_what_globset_matches() {
        let globs = [
            "*.rs",
            "x*.rs",
            "**/target",
            "node_modules",
            "src/**/*.rs",
            "*a?b",
            "[a-c]*",
            "[!a-c]*",
            "{a,b}*z",
            "**/.git/**",
            "é*",
            "/abs",
            "abc*",
            "*xyz",
            "**/*.min.js",
            "a\\*b",
            "*",
            "**",
        ];
        let names: [&[u8]; 20] = [
            b"main.rs",
            b"xy.rs",
            b"a/b/target",
            b"node_modules",
            b"src/a/b.rs",
            b"zzaqb",
            b"cat",
            b"dog",
            b"bz",
            b"w/.git/x",
            "été".as_bytes(),
            b"\xff\xfe.rs",
            b"\xc3\xa9\xff",
            b"a\nb.rs",
            b"/abs",
            b"abcdef",
            b"wxyz",
            b"d/e.min.js",
            b"a*b",
            b"",
        ];
        for sep in [false, true] {
            let built: Vec<Glob> = globs
                .iter()
                .map(|g| GlobBuilder::new(g).literal_separator(sep).build().unwrap())
                .collect();
            let mut theirs = GlobSetBuilder::new();
            for g in &built {
                theirs.add(g.clone());
            }
            let theirs = theirs.build().unwrap();
            for limits in [Limits::Shell, Limits::Call] {
                let ours = Set::new(&built, limits).unwrap();
                for name in names {
                    let path = Path::new(OsStr::from_bytes(name));
                    assert_eq!(ours.matches(name), theirs.matches(path), "{sep} {name:?}");
                    assert_eq!(ours.is_match(name), theirs.is_match(path), "{sep} {name:?}");
                    for g in &built {
                        let m = Matcher::new(g.clone(), limits).unwrap();
                        let one = Set::new([g], limits).unwrap();
                        let expected = g.compile_matcher().is_match(path);
                        assert_eq!(m.is_match(name), expected, "{g} {name:?}");
                        assert_eq!(one.is_match(name), expected, "{g} {name:?}");
                    }
                }
            }
        }
        let empty = Set::new([], Limits::Call).unwrap();
        assert!(empty.is_empty() && Set::empty().is_empty());
        assert!(!empty.is_match(b"x") && empty.matches(b"x").is_empty());
    }

    /// A set of globs that each match a literal extension, and only that
    /// (`*.log`, `**/*.rs`), is matched by the extension, as globset matches
    /// it, with no regex; any other set, or such a glob beside another, by
    /// its regex. Either way, the same answers as globset's.
    #[test]
    fn p5_sec_08_a_set_of_extensions_is_matched_by_the_extension() {
        let names: [&[u8]; 20] = [
            b"a.log",
            b".log",
            b"log",
            b"catalog",
            b"a/b.log",
            b"a.log/b",
            b"a/.log",
            b"/x.log",
            b"x.LOG",
            b"a.b.log",
            b"a\n.log",
            b"\xff.log",
            b"a.logx",
            b"a.",
            b".",
            b"",
            b"a.rs",
            b"d.e/f.rs",
            b"a.tar-gz",
            b"a.min.js",
        ];
        // The globs, `literal_separator`, case-insensitive, and whether the
        // set is matched by the extension.
        let sets: [(&[&str], bool, bool, bool); 12] = [
            (&["**/*.log"], true, false, true),
            (&["**/*.log"], false, false, true),
            (&["*.log"], false, false, true),
            (&["*.log", "**/*.rs", "*.log"], false, false, true),
            (&["**/*.log", "**/*.rs", "**/*.a_1"], true, false, true),
            // `*` that cannot match `/`: names without one only.
            (&["*.log"], true, false, false),
            (&["**/*.log"], true, true, false),
            (&["**/*.log", "**/target"], true, false, false),
            (&["**/*.min.js"], true, false, false),
            (&["**/*.tar-gz"], true, false, false),
            (&["**/*."], true, false, false),
            (&["**/*.é"], true, false, false),
        ];
        for (globs, sep, casei, by_extension) in sets {
            let built: Vec<Glob> = globs
                .iter()
                .map(|g| {
                    GlobBuilder::new(g)
                        .literal_separator(sep)
                        .case_insensitive(casei)
                        .build()
                        .unwrap()
                })
                .collect();
            let mut theirs = GlobSetBuilder::new();
            for g in &built {
                theirs.add(g.clone());
            }
            let theirs = theirs.build().unwrap();
            for limits in [Limits::Shell, Limits::Call] {
                let ours = Set::new(&built, limits).unwrap();
                assert_eq!(ours.by_extension(), by_extension, "{globs:?} {sep}");
                for name in names {
                    let path = Path::new(OsStr::from_bytes(name));
                    let why = format!("{globs:?} {sep} {casei} {name:?}");
                    assert_eq!(ours.matches(name), theirs.matches(path), "{why}");
                    assert_eq!(ours.is_match(name), theirs.is_match(path), "{why}");
                }
            }
        }
    }

    /// Braces nested past [`BRACE_DEPTH`] are refused before globset
    /// builds the glob, whose recursion they would take past a thread's
    /// stack; up to it, every glob compiles, whatever its braces hold, and
    /// braces escaped or in a class are not braces, as globset's parser
    /// reads them.
    #[test]
    fn p5_sec_08_a_glob_nested_past_the_brace_limit_is_refused_before_it_is_built() {
        // `depth` braces opened by `open`, around `inner`, each closed by
        // `close`: `{` alone is one level of the regex a brace, `{a,` two,
        // `{a,x` three, the most a brace can be; and `**/a`, four inside the
        // innermost, the most anything there can be.
        let shaped = |open: &str, inner: &str, close: &str, depth: usize| {
            format!("{}{inner}{}", open.repeat(depth), close.repeat(depth))
        };
        let opens = [
            "{", "{a,", "{a,x", "{a,[x]", "{[!a],x*", "{a,**/", "{**/a,x", "{\\{,x?",
        ];
        let inners = ["z", "**/a", "a/**/b", "[!]]", "\\}", "*?"];
        // As `--glob`, `--exclude` and `[excludes]` build it.
        let separated = |glob: &str| GlobBuilder::new(glob).literal_separator(true).build();
        // At the limit every shape compiles, from a shell as in a call, as
        // its own glob or as one of `--glob` and `--exclude` (a `**/` before
        // it); a call's size limits may refuse it, never as unmatchable.
        for open in opens {
            for inner in inners {
                for close in ["}", "y}", "/**}"] {
                    let glob = shaped(open, inner, close, BRACE_DEPTH);
                    for glob in [glob.clone(), format!("**/{glob}")] {
                        assert_eq!(nesting(&glob), Ok(()), "{glob}");
                        let built = [separated(&glob).unwrap(), Glob::new(&glob).unwrap()];
                        for built in built {
                            assert!(Set::new([&built], Limits::Shell).is_ok(), "{glob}");
                            let in_call = [
                                Set::new([&built], Limits::Call).map(drop),
                                Matcher::new(built, Limits::Call).map(drop),
                            ];
                            for result in in_call {
                                assert!(
                                    matches!(
                                        result,
                                        Ok(())
                                            | Err(
                                                GlobError::TooLarge(_) | GlobError::SetTooLarge(_)
                                            )
                                    ),
                                    "{glob}: {result:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
        // Past it, regex refuses the deepest shapes: three levels a brace
        // from 84 braces, and with a `**/` opening the innermost branch
        // (`{a,**/ay}`) from 82. The check refuses every shape first.
        for (open, inner, close, depth) in [("{a,x", "z", "}", 84), ("{a,", "**/a", "y}", 82)] {
            let glob = shaped(open, inner, close, depth);
            assert_eq!(
                Set::new([&Glob::new(&glob).unwrap()], Limits::Shell).unwrap_err(),
                GlobError::Unmatchable,
                "{glob}"
            );
        }
        for open in opens {
            for depth in [BRACE_DEPTH + 1, 84, 100_000] {
                assert_eq!(
                    nesting(&shaped(open, "z", "}", depth)),
                    Err(GlobError::TooDeep(BRACE_DEPTH)),
                    "{open} {depth}"
                );
            }
        }
        let nested = |depth: usize| shaped("{", "a", "}", depth);
        assert_eq!(
            GlobError::TooDeep(BRACE_DEPTH).to_string(),
            "the glob nests braces more than 80 deep"
        );
        // Empty braces nest too, though they compile to nothing; and braces
        // left open.
        let empty = format!("x{}{}", "{".repeat(300), "}".repeat(300));
        assert_eq!(nesting(&empty), Err(GlobError::TooDeep(BRACE_DEPTH)));
        assert_eq!(
            nesting(&"{".repeat(BRACE_DEPTH + 1)),
            Err(GlobError::TooDeep(BRACE_DEPTH))
        );
        // Not braces: escaped, or in a class (after `!` or `^`, or first),
        // or in a class left open, which globset refuses.
        for not in ["\\{", "[{]", "[!{]", "[^{]", "[]{]", "[!]{]", "[{"] {
            let glob = not.repeat(1000);
            assert_eq!(nesting(&glob), Ok(()), "{not}");
            // globset reads them alike: a thousand braces nested would
            // overflow this thread's stack.
            assert_eq!(Glob::new(&glob).is_ok(), not != "[{", "{not}");
        }
        // A class closes at its first `]` but a leading one, and `\` in it
        // escapes nothing: the braces after it count.
        for class in ["[]]", "[\\]", "[!]]"] {
            let after = format!("{class}{}", "{".repeat(BRACE_DEPTH + 1));
            assert_eq!(
                nesting(&after),
                Err(GlobError::TooDeep(BRACE_DEPTH)),
                "{class}"
            );
        }
        // Braces side by side do not nest; a `}` that closes nothing, which
        // globset refuses, takes no level away.
        assert_eq!(nesting(&"{a,b}".repeat(10_000)), Ok(()));
        let unopened = format!("}}{}", nested(BRACE_DEPTH + 1));
        assert_eq!(nesting(&unopened), Err(GlobError::TooDeep(BRACE_DEPTH)));
    }

    /// `*a` repeated: about 50 bytes of automaton for each byte of glob.
    fn stars(units: usize) -> Glob {
        Glob::new(&format!("g{}", "*a".repeat(units))).unwrap()
    }

    /// A glob or a set past its size limit is an error, whichever the
    /// limits, and never a panic, where globset's `compile_matcher` panics.
    #[test]
    fn p5_sec_08_a_glob_past_its_size_limit_is_an_error() {
        // About 1 MiB of automata: past a tool call's limits, within a
        // shell's.
        let mid = stars(10_000);
        assert_eq!(
            Matcher::new(mid.clone(), Limits::Call).unwrap_err(),
            GlobError::TooLarge(CALL_NFA_BYTES)
        );
        assert!(Matcher::new(mid.clone(), Limits::Shell).is_ok());
        let many: Vec<Glob> = (0..5).map(|_| mid.clone()).collect();
        assert_eq!(
            Set::new(&many, Limits::Call).unwrap_err(),
            GlobError::SetTooLarge(CALL_SET_NFA_BYTES)
        );
        assert!(Set::new(&many, Limits::Shell).is_ok());
        // About 12 MiB: past a shell's too.
        let big = stars(120_000);
        assert_eq!(
            Matcher::new(big.clone(), Limits::Shell).unwrap_err(),
            GlobError::TooLarge(NFA_BYTES)
        );
        assert_eq!(
            Set::new([&big], Limits::Shell).unwrap_err(),
            GlobError::SetTooLarge(NFA_BYTES)
        );
        assert_eq!(
            GlobError::TooLarge(16384).to_string(),
            "the glob compiles to more than 16384 bytes, the most one may take"
        );
    }
}
