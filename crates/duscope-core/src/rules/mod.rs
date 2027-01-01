//! The vendored rule tables: `classes.toml`, the file classes `by-type` and
//! the treemap use, and `caches.toml`, the cache rules `caches` and
//! `scan --exclude-caches` use. Both are data reviewed like code (a rule
//! change is a pull request of its own); their schemas are in
//! `docs/rules.md`.
//!
//! A user table (`--classes FILE`, `[classes] extra` and `[caches] extra` in
//! the config file) is read with the same loader and merged over the
//! vendored one.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::ops::Range;
use std::sync::OnceLock;

use duscope_walk::glob::{Limits, Matcher, Set, nesting};
use globset::Glob;
use serde::Deserialize;

use crate::CoreError;
use crate::config::{CHECKED_GLOB_TEXT, CHECKED_GLOBS};

/// The vendored `classes.toml`.
pub const CLASSES_TOML: &str = include_str!("classes.toml");
/// The vendored `caches.toml`.
pub const CACHES_TOML: &str = include_str!("caches.toml");

/// The seven file classes, in the order the legend lists them; `Other` is
/// always last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    /// Source code, WebAssembly modules, and what package managers install
    /// beside them.
    Code,
    /// Images, video, audio, fonts.
    Media,
    /// Compressed archives, disk images and installers.
    Archives,
    /// Databases, caches, blobs, structured data, VM disks.
    Data,
    /// Compiled objects, libraries, frameworks, symbols.
    Binaries,
    /// Text, documents, PDFs, mail and logs.
    Docs,
    /// No extension, an unknown one, and pooled remainders.
    Other,
}

impl Class {
    /// Every class, in legend order.
    pub const ALL: [Class; 7] = [
        Class::Code,
        Class::Media,
        Class::Archives,
        Class::Data,
        Class::Binaries,
        Class::Docs,
        Class::Other,
    ];

    /// The class as tables and the envelope spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Code => "code",
            Class::Media => "media",
            Class::Archives => "archives",
            Class::Data => "data",
            Class::Binaries => "binaries",
            Class::Docs => "docs",
            Class::Other => "other",
        }
    }
}

impl fmt::Display for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The suffixes kept whole by [`ext`]: `photo-dump.tar.gz` is `tar.gz`.
const WHOLE_SUFFIXES: [&str; 5] = ["tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tar.lz4"];

/// The longest extension: a longer suffix is no extension at all.
const EXT_MAX: usize = 16;

/// A name's extension: its last suffix, lower-cased, at most 16 bytes of
/// `[A-Za-z0-9+~-]`, with the five `tar.*` suffixes kept whole. Empty for a
/// dotfile (`.bashrc`), an undotted name and a trailing dot.
pub fn ext(name: &[u8]) -> String {
    let lower = name.to_ascii_lowercase();
    for whole in WHOLE_SUFFIXES {
        if let Some(stem) = lower.strip_suffix(whole.as_bytes())
            && stem.len() > 1
            && stem.ends_with(b".")
        {
            return whole.to_owned();
        }
    }
    let Some(dot) = lower.iter().rposition(|&b| b == b'.') else {
        return String::new();
    };
    let suffix = &lower[dot + 1..];
    let valid = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'~' | b'-');
    if dot == 0 || suffix.is_empty() || suffix.len() > EXT_MAX || !suffix.iter().all(valid) {
        return String::new();
    }
    String::from_utf8_lossy(suffix).into_owned()
}

/// A directory rule's pattern: one glob per path component, matched
/// against the last components of a directory's path.
#[derive(Debug, Clone)]
struct DirPattern {
    source: String,
    components: Vec<Matcher>,
}

impl DirPattern {
    fn new(source: &str, limits: Limits) -> Result<DirPattern, String> {
        let components = source
            .split('/')
            .map(|part| {
                if part.is_empty() {
                    return Err(format!("{source:?} has an empty path component"));
                }
                nesting(part).map_err(|e| format!("{source:?}: {e}"))?;
                let glob = Glob::new(part).map_err(|e| format!("{source:?}: {e}"))?;
                Matcher::new(glob, limits).map_err(|e| format!("{source:?}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(DirPattern {
            source: source.to_owned(),
            components,
        })
    }

    /// The sort key that puts the most specific pattern first.
    fn specificity(&self) -> (std::cmp::Reverse<usize>, usize) {
        let globbed = self
            .source
            .split('/')
            .filter(|part| part.contains(['*', '?', '[', '{', '\\']))
            .count();
        (std::cmp::Reverse(self.components.len()), globbed)
    }

    /// Whether the last components of `path` match, the last against the
    /// last.
    fn matches<C: AsRef<[u8]>>(&self, path: &[C]) -> bool {
        path.len() >= self.components.len()
            && self
                .components
                .iter()
                .rev()
                .zip(path.iter().rev())
                .all(|(glob, part)| {
                    glob.is_match(String::from_utf8_lossy(part.as_ref()).as_bytes())
                })
    }
}

/// The class rules: the extension map and the directory rules.
#[derive(Debug, Clone)]
pub struct Classes {
    ext: BTreeMap<String, Class>,
    /// In precedence order: a user table's rules come before the vendored
    /// ones.
    dir: Vec<(DirPattern, Class)>,
    /// Every directory rule's last component, as one set built when first
    /// asked: a directory whose name matches none of them matches no rule,
    /// and one pass over the set names the rules worth trying. `None` when
    /// the set could not be built: every rule is tried.
    last: OnceLock<Option<Set>>,
    /// What the rules' globs may hold: a tool call's when the table, or
    /// one merged into it, was read in one.
    limits: Limits,
}

/// A classes table as read, every key with its place in the text so an
/// error can name its line whatever the TOML shape (a dotted key, an
/// inline table, a byte-order mark).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassesFile {
    #[serde(default)]
    ext: BTreeMap<toml::Spanned<String>, Class>,
    #[serde(default)]
    dir: BTreeMap<toml::Spanned<String>, Class>,
}

impl Classes {
    /// The vendored table.
    ///
    /// # Panics
    ///
    /// Never: this crate's tests load the vendored file.
    pub fn vendored() -> Classes {
        Classes::parse(CLASSES_TOML, "classes.toml").unwrap_or_else(|e| panic!("{e}"))
    }

    /// A table read from TOML text; `file` names it in errors. In an MCP
    /// tool call its directory rules hold at most [`CHECKED_GLOBS`] path
    /// components and [`CHECKED_GLOB_TEXT`] bytes, and each is compiled
    /// within a tool call's [`Limits`]: the table fails at the key that
    /// passes a bound, before that key is compiled.
    pub fn parse(text: &str, file: &str) -> Result<Classes, CoreError> {
        let parsed: ClassesFile = toml::from_str(text).map_err(|e| toml_error(text, file, &e))?;
        let mut ext_map = BTreeMap::new();
        for (key, class) in parsed.ext {
            let span = key.span();
            let key = key.into_inner();
            if key.is_empty() || ext(format!("x.{key}").as_bytes()) != key {
                return Err(span_error(
                    text,
                    file,
                    &span,
                    format!("{key:?} is not an extension duscope's ext rule can produce"),
                ));
            }
            ext_map.insert(key, class);
        }
        let mut dir = Vec::with_capacity(parsed.dir.len());
        let bounded = crate::live::is_checked();
        let limits = Limits::of(bounded);
        let (mut components, mut bytes) = (0_usize, 0_usize);
        for (key, class) in parsed.dir {
            components = components.saturating_add(key.as_ref().split('/').count());
            bytes = bytes.saturating_add(key.as_ref().len());
            if bounded && bytes > CHECKED_GLOB_TEXT {
                return Err(span_error(
                    text,
                    file,
                    &key.span(),
                    format!(
                        "the directory rules hold more than {CHECKED_GLOB_TEXT} bytes of globs, \
                         the most an MCP tool call compiles"
                    ),
                ));
            }
            if bounded && components > CHECKED_GLOBS {
                return Err(span_error(
                    text,
                    file,
                    &key.span(),
                    format!(
                        "the directory rules hold more than {CHECKED_GLOBS} path components, \
                         the most an MCP tool call compiles"
                    ),
                ));
            }
            let pattern = DirPattern::new(key.as_ref(), limits)
                .map_err(|message| span_error(text, file, &key.span(), message))?;
            dir.push((pattern, class));
        }
        // The most specific rule is tried first: more path components, then
        // fewer globbed ones; the sort is stable, so keys break ties.
        dir.sort_by_key(|(pattern, _)| pattern.specificity());
        Ok(Classes {
            ext: ext_map,
            dir,
            last: OnceLock::new(),
            limits,
        })
    }

    /// This table with `user` merged over it: the user's extensions replace
    /// the same keys, and the user's directory rules are tried first.
    #[must_use]
    pub fn merged(mut self, user: Classes) -> Classes {
        self.ext.extend(user.ext);
        let mut dir = user.dir;
        dir.append(&mut self.dir);
        Classes {
            ext: self.ext,
            dir,
            last: OnceLock::new(),
            limits: tighter(self.limits, user.limits),
        }
    }

    /// The class of an extension, as [`ext`] returns it; `None` when the
    /// table does not list it.
    pub fn of_ext(&self, ext: &str) -> Option<Class> {
        self.ext.get(ext).copied()
    }

    /// The class of a directory whose path, as components, is `path`; `None`
    /// when no directory rule matches, or once the tool call is stopped.
    pub fn of_dir<C: AsRef<[u8]>>(&self, path: &[C]) -> Option<Class> {
        // A table's globs may take long to match (P5-SEC-08): a stopped
        // call, whose answer has gone, matches no more of them.
        let stopped = crate::live::cancelled;
        let found = |(pattern, _): &&(DirPattern, Class)| !stopped() && pattern.matches(path);
        let last = self.last.get_or_init(|| {
            let lasts = self
                .dir
                .iter()
                .filter_map(|(pattern, _)| pattern.components.last());
            Set::new(lasts.map(Matcher::glob), self.limits).ok()
        });
        let Some(last) = last else {
            return self.dir.iter().find(found).map(|&(_, class)| class);
        };
        if stopped() {
            return None;
        }
        // The rules whose last component matches, in precedence order.
        let mut tried = last.matches(String::from_utf8_lossy(path.last()?.as_ref()).as_bytes());
        tried.sort_unstable();
        tried
            .into_iter()
            .filter_map(|i| self.dir.get(i))
            .find(found)
            .map(|&(_, class)| class)
    }

    /// The directory rules' keys, in precedence order.
    pub fn dir_rules(&self) -> impl Iterator<Item = &str> {
        self.dir.iter().map(|(pattern, _)| pattern.source.as_str())
    }

    /// The extension map.
    pub fn ext_rules(&self) -> impl Iterator<Item = (&str, Class)> {
        self.ext.iter().map(|(key, &class)| (key.as_str(), class))
    }
}

/// The fixed set of commands that regenerate a cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
pub enum Regenerable {
    /// `npm install`.
    #[serde(rename = "npm install")]
    Npm,
    /// `cargo build`.
    #[serde(rename = "cargo build")]
    Cargo,
    /// `pip install`.
    #[serde(rename = "pip install")]
    Pip,
    /// `gradle build`.
    #[serde(rename = "gradle build")]
    Gradle,
    /// `cmake --build`.
    #[serde(rename = "cmake --build")]
    Cmake,
    /// `pod install`.
    #[serde(rename = "pod install")]
    Pod,
    /// `composer install`.
    #[serde(rename = "composer install")]
    Composer,
    /// `xcodebuild`.
    #[serde(rename = "xcodebuild")]
    Xcodebuild,
    /// A cache whose tool is not known (a `CACHEDIR.TAG`).
    #[serde(rename = "unknown")]
    Unknown,
}

impl Regenerable {
    /// The command as the envelope spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Regenerable::Npm => "npm install",
            Regenerable::Cargo => "cargo build",
            Regenerable::Pip => "pip install",
            Regenerable::Gradle => "gradle build",
            Regenerable::Cmake => "cmake --build",
            Regenerable::Pod => "pod install",
            Regenerable::Composer => "composer install",
            Regenerable::Xcodebuild => "xcodebuild",
            Regenerable::Unknown => "unknown",
        }
    }
}

/// What confirms that a directory is the cache a rule names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirm {
    /// One of these files in the directory's parent, or in any ancestor
    /// of it ([`MarkersIn`]).
    Markers(Vec<String>),
    /// The directory's parent path ends with these components.
    Under(Vec<String>),
    /// A valid `CACHEDIR.TAG` inside the directory, whatever its name.
    CachedirTag,
}

/// Where a rule confirmed by markers looks for them (`markers_in`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkersIn {
    /// Only in the directory's parent, where a tool puts its cache beside
    /// its marker and where `scan --exclude-caches` looks: the default, and
    /// the vendored rules' for the names a source folder takes too
    /// (`target`, `build`, `vendor`, `venv`, `Pods`).
    #[default]
    Parent,
    /// In every ancestor, the nearest first: for the names only a tool
    /// gives (`node_modules`, `__pycache__`, the tools' dot-directories),
    /// found below their marker without one beside them.
    Ancestors,
}

/// One cache rule.
#[derive(Debug, Clone)]
pub struct CacheRule {
    /// The directory name or glob; `None` for the `CACHEDIR.TAG` rule.
    pub name: Option<String>,
    /// What confirms the match.
    pub confirm: Confirm,
    /// Where a rule confirmed by markers looks for them; the other rules
    /// look for none.
    pub markers_in: MarkersIn,
    /// What regenerates the cache.
    pub regenerable_by: Regenerable,
    matcher: Option<Matcher>,
}

impl CacheRule {
    /// Whether a directory's name matches the rule's name; never for the
    /// `CACHEDIR.TAG` rule, nor once the tool call is stopped: a table's
    /// names may take long to match, and each directory asks every rule
    /// about every directory above it (P5-SEC-08).
    pub fn name_matches(&self, name: &[u8]) -> bool {
        !crate::live::cancelled()
            && self
                .matcher
                .as_ref()
                .is_some_and(|m| m.is_match(String::from_utf8_lossy(name).as_bytes()))
    }

    /// Whether the rule takes a directory whose path, as components, is
    /// `path`: `has_marker` says whether a directory the rule looks in (the
    /// parent, or any ancestor: [`MarkersIn`]) holds a file of that name,
    /// `cachedir_tag` whether the directory holds a valid `CACHEDIR.TAG`.
    pub fn matches(
        &self,
        path: &[&[u8]],
        mut has_marker: impl FnMut(&str) -> bool,
        cachedir_tag: bool,
    ) -> bool {
        let Some((name, parent)) = path.split_last() else {
            return false;
        };
        match &self.confirm {
            Confirm::CachedirTag => cachedir_tag,
            Confirm::Markers(markers) => {
                self.name_matches(name) && markers.iter().any(|m| has_marker(m))
            }
            Confirm::Under(under) => {
                self.name_matches(name)
                    && parent.len() >= under.len()
                    && under
                        .iter()
                        .rev()
                        .zip(parent.iter().rev())
                        .all(|(u, p)| u.as_bytes() == *p)
            }
        }
    }

    /// For a rule confirmed by markers, the directory holding one of them
    /// that confirms the directory whose path, as components, is `path`, as
    /// its number of components: `holds(k, marker)` says whether
    /// `path[..k]` holds a file `marker`. A rule of [`MarkersIn::Parent`]
    /// asks the parent alone: a `target` among a crate's sources is not
    /// cargo's, though the crate's `Cargo.toml` lies above it. One of
    /// [`MarkersIn::Ancestors`] asks each ancestor, nearest first, and
    /// stops at one the rule's name matches: a marker beyond it confirms
    /// that ancestor, and the directory is inside it.
    pub fn marker_at(
        &self,
        path: &[&[u8]],
        mut holds: impl FnMut(usize, &str) -> bool,
    ) -> Option<usize> {
        let Confirm::Markers(markers) = &self.confirm else {
            return None;
        };
        let name = path.last()?;
        if !self.name_matches(name) {
            return None;
        }
        // The parent has one component fewer than the directory.
        let parent = path.len() - 1;
        let farthest = match self.markers_in {
            MarkersIn::Parent => parent,
            MarkersIn::Ancestors => 0,
        };
        for k in (farthest..=parent).rev() {
            if markers.iter().any(|m| holds(k, m)) {
                return Some(k);
            }
            if k > 0 && self.name_matches(path[k - 1]) {
                return None;
            }
        }
        None
    }
}

/// The cache rules.
#[derive(Debug, Clone)]
pub struct Caches {
    /// In precedence order: a user table's rules come first.
    rules: Vec<CacheRule>,
    /// What the rules' names may hold: a tool call's when the table, or
    /// one merged into it, was read in one.
    limits: Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CachesFile {
    #[serde(default)]
    rule: Vec<toml::Spanned<RuleFile>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    name: Option<String>,
    #[serde(default)]
    markers: Vec<String>,
    markers_in: Option<MarkersIn>,
    under: Option<String>,
    #[serde(default)]
    cachedir_tag: bool,
    regenerable_by: Regenerable,
}

impl Caches {
    /// The rules whose name matches `name`, whatever confirms them.
    pub fn named(&self, name: &[u8]) -> impl Iterator<Item = &CacheRule> {
        self.rules
            .iter()
            .filter(move |rule| rule.name_matches(name))
    }

    /// The vendored table.
    ///
    /// # Panics
    ///
    /// Never: this crate's tests load the vendored file.
    pub fn vendored() -> Caches {
        Caches::parse(CACHES_TOML, "caches.toml").unwrap_or_else(|e| panic!("{e}"))
    }

    /// A table read from TOML text; `file` names it in errors. In an MCP
    /// tool call its rules hold at most [`CHECKED_GLOBS`] names and
    /// [`CHECKED_GLOB_TEXT`] bytes of them, and each is compiled within a
    /// tool call's [`Limits`]: the table fails at the rule that passes a
    /// bound, before its name is compiled.
    pub fn parse(text: &str, file: &str) -> Result<Caches, CoreError> {
        let parsed: CachesFile = toml::from_str(text).map_err(|e| toml_error(text, file, &e))?;
        let mut rules = Vec::with_capacity(parsed.rule.len());
        let bounded = crate::live::is_checked();
        let limits = Limits::of(bounded);
        let (mut names, mut bytes) = (0_usize, 0_usize);
        for spanned in parsed.rule {
            let span = spanned.span();
            let rule = spanned.into_inner();
            let fail = |message: &str| CoreError::Rules {
                file: file.to_owned(),
                line: line_of(text, &span),
                message: message.to_owned(),
            };
            let confirm = match (
                rule.cachedir_tag,
                &rule.name,
                rule.markers.is_empty(),
                &rule.under,
            ) {
                (true, None, true, None) => Confirm::CachedirTag,
                (true, ..) => {
                    return Err(fail("a cachedir_tag rule takes no name, markers or under"));
                }
                (false, None, ..) => {
                    return Err(fail("a rule needs a name, or cachedir_tag = true"));
                }
                (false, Some(_), false, None) => Confirm::Markers(rule.markers),
                (false, Some(_), true, Some(under)) => {
                    let parts: Vec<String> = under.split('/').map(str::to_owned).collect();
                    if parts.iter().any(String::is_empty) {
                        return Err(fail("under has an empty path component"));
                    }
                    Confirm::Under(parts)
                }
                (false, Some(_), false, Some(_)) => {
                    return Err(fail("a rule takes markers or under, not both"));
                }
                (false, Some(_), true, None) => {
                    return Err(fail("a named rule needs markers or under"));
                }
            };
            if let Confirm::Markers(markers) = &confirm
                && markers.iter().any(|m| m.is_empty() || m.contains('/'))
            {
                return Err(fail("a marker is a file name"));
            }
            if rule.markers_in.is_some() && !matches!(confirm, Confirm::Markers(_)) {
                return Err(fail(
                    "markers_in goes with markers, not with under or cachedir_tag",
                ));
            }
            let matcher = match &rule.name {
                Some(name) if name.contains('/') || name.is_empty() => {
                    return Err(fail("a rule's name is one path component"));
                }
                Some(name) => {
                    names = names.saturating_add(1);
                    bytes = bytes.saturating_add(name.len());
                    if bounded && names > CHECKED_GLOBS {
                        return Err(fail(&format!(
                            "the rules hold more than {CHECKED_GLOBS} names, the most an MCP \
                             tool call compiles"
                        )));
                    }
                    if bounded && bytes > CHECKED_GLOB_TEXT {
                        return Err(fail(&format!(
                            "the rules' names hold more than {CHECKED_GLOB_TEXT} bytes of \
                             globs, the most an MCP tool call compiles"
                        )));
                    }
                    nesting(name).map_err(|e| fail(&format!("{name:?}: {e}")))?;
                    let glob = Glob::new(name).map_err(|e| fail(&e.to_string()))?;
                    Some(Matcher::new(glob, limits).map_err(|e| fail(&format!("{name:?}: {e}")))?)
                }
                None => None,
            };
            rules.push(CacheRule {
                name: rule.name,
                confirm,
                markers_in: rule.markers_in.unwrap_or_default(),
                regenerable_by: rule.regenerable_by,
                matcher,
            });
        }
        Ok(Caches { rules, limits })
    }

    /// This table with `user`'s rules tried first.
    #[must_use]
    pub fn merged(mut self, user: Caches) -> Caches {
        let mut rules = user.rules;
        rules.append(&mut self.rules);
        self.rules = rules;
        self.limits = tighter(self.limits, user.limits);
        self
    }

    /// What the rules' names may hold, for a set built of them.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The rules, in precedence order.
    pub fn rules(&self) -> &[CacheRule] {
        &self.rules
    }

    /// Whether `name` is the marker of a vendored rule (`package.json`,
    /// `Cargo.toml` and the others in `caches.toml`), whatever table is in
    /// force.
    pub fn vendored_marker(name: &str) -> bool {
        static MARKERS: OnceLock<Vec<String>> = OnceLock::new();
        let markers = MARKERS.get_or_init(|| {
            let rules = Caches::vendored().rules.into_iter();
            rules
                .flat_map(|rule| match rule.confirm {
                    Confirm::Markers(markers) => markers,
                    Confirm::Under(_) | Confirm::CachedirTag => Vec::new(),
                })
                .collect()
        });
        markers.iter().any(|marker| marker == name)
    }

    /// The first rule a directory matches: `path` is its path as
    /// components, `has_marker` says whether an ancestor of it holds a file
    /// of that name, and `cachedir_tag` whether it holds a valid
    /// `CACHEDIR.TAG` ([`Caches::taking`], every ancestor answering alike).
    pub fn matching(
        &self,
        path: &[&[u8]],
        mut has_marker: impl FnMut(&str) -> bool,
        cachedir_tag: bool,
    ) -> Option<&CacheRule> {
        self.taking(path, |_, m| has_marker(m), cachedir_tag)
            .map(|(rule, _)| rule)
    }

    /// The rule that takes a directory, and for a rule confirmed by markers
    /// the ancestor holding the marker ([`CacheRule::marker_at`]): `path`
    /// is the directory's path as components, `holds(k, marker)` says
    /// whether `path[..k]` holds a file `marker`, and `cachedir_tag`
    /// whether the directory holds a valid `CACHEDIR.TAG`.
    ///
    /// The rules are tried in order. Among the rules confirmed by markers,
    /// the one whose marker is nearest wins, the earlier on a tie: a
    /// `build` with `CMakeLists.txt` in its parent is cmake's, though a
    /// `build.gradle` further up would confirm gradle's rule, listed first.
    /// A rule confirmed otherwise wins only ahead of every marker rule that
    /// takes the directory.
    pub fn taking(
        &self,
        path: &[&[u8]],
        mut holds: impl FnMut(usize, &str) -> bool,
        cachedir_tag: bool,
    ) -> Option<(&CacheRule, Option<usize>)> {
        let mut nearest: Option<(&CacheRule, usize)> = None;
        for rule in &self.rules {
            if let Confirm::Markers(_) = rule.confirm {
                if let Some(k) = rule.marker_at(path, &mut holds)
                    && nearest.is_none_or(|(_, at)| k > at)
                {
                    nearest = Some((rule, k));
                }
            } else if nearest.is_none() && rule.matches(path, |_| false, cachedir_tag) {
                return Some((rule, None));
            }
        }
        nearest.map(|(rule, k)| (rule, Some(k)))
    }

    /// The rules as the scanner takes them for `--exclude-caches`: a name
    /// and the markers it looks for in the directory's parent listing, as a
    /// rule of [`MarkersIn::Parent`] does (one of [`MarkersIn::Ancestors`]
    /// confirms more, which the scanner enters). Only rules confirmed by
    /// markers compile. A rule confirmed by an ancestor
    /// path (the one such rule, `DerivedData`, is Xcode's) has no marker the
    /// walker could check, and its name alone would exclude every directory
    /// so named; the `CACHEDIR.TAG` rule is the scanner's own check.
    pub fn compile(&self) -> Vec<duscope_walk::CacheRule> {
        self.rules
            .iter()
            .filter_map(|rule| match (&rule.confirm, &rule.matcher) {
                // The glob the loader compiled, not a second compile whose
                // failure would drop the rule.
                (Confirm::Markers(markers), Some(matcher)) => Some(duscope_walk::CacheRule {
                    name: matcher.clone(),
                    markers: markers.iter().map(OsString::from).collect(),
                }),
                _ => None,
            })
            .collect()
    }
}

/// A tool call's limits if either is one, else a shell's.
fn tighter(a: Limits, b: Limits) -> Limits {
    if a == Limits::Call || b == Limits::Call {
        Limits::Call
    } else {
        Limits::Shell
    }
}

/// The 1-based line of the start of `span` in `text`.
pub(crate) fn line_of(text: &str, span: &Range<usize>) -> usize {
    // Bytes, not a str slice: a span need not fall on a char boundary.
    let before = &text.as_bytes()[..span.start.min(text.len())];
    #[cfg(test)]
    scanned(before.len());
    before.split(|&b| b == b'\n').count()
}

/// Where each line of a text starts, found in one pass over it: the line of
/// each of many spans by a binary search, where [`line_of`] reads the text
/// from its start for each.
pub(crate) struct LineStarts(Vec<usize>);

impl LineStarts {
    /// The offset after each `\n` of `text`, in order.
    pub(crate) fn new(text: &str) -> LineStarts {
        let bytes = text.as_bytes();
        #[cfg(test)]
        scanned(bytes.len());
        let starts = bytes.iter().enumerate();
        LineStarts(
            starts
                .filter_map(|(at, &b)| (b == b'\n').then_some(at + 1))
                .collect(),
        )
    }

    /// The 1-based line of the start of `span`, as [`line_of`] gives it:
    /// the first line, and one more for each later line that starts at or
    /// before the span. No line starts past the text's end, so a span past
    /// it is on the last line.
    pub(crate) fn line(&self, span: &Range<usize>) -> usize {
        self.0.partition_point(|&start| start <= span.start) + 1
    }
}

#[cfg(test)]
thread_local! {
    /// The bytes this thread's lookups of a line have read for newlines:
    /// what a test bounds the work of a parse's lines by.
    pub(crate) static SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `bytes` read for newlines in [`SCANNED`].
#[cfg(test)]
fn scanned(bytes: usize) {
    SCANNED.with(|n| n.set(n.get().saturating_add(bytes)));
}

/// A TOML parse error, with the line it points at.
fn toml_error(text: &str, file: &str, error: &toml::de::Error) -> CoreError {
    CoreError::Rules {
        file: file.to_owned(),
        line: error.span().map_or(1, |span| line_of(text, &span)),
        message: error.message().to_owned(),
    }
}

/// An invalid rule whose key is at `span` in `text`.
fn span_error(text: &str, file: &str, span: &Range<usize>, message: String) -> CoreError {
    CoreError::Rules {
        file: file.to_owned(),
        line: line_of(text, span),
        message,
    }
}

#[cfg(test)]
mod tests;
