//! `--roots`: the directories an MCP client may reach, and the checks every
//! tool's paths and saved scans go through.
//!
//! The roots are canonicalised once, at startup, and a root that lies under
//! another is dropped: the outer one holds all it does, and a tool called
//! without a path reads the one root left. A root as given stays a root a
//! client may not remove ([`Roots::bound_item`]). A path a client sends is
//! refused (`refused_path`) when it holds a `..`, which could climb out of a
//! root. Otherwise it is walked from `/` one part at a time, through
//! descriptors (`Roots::walk`): each directory opened relative to the one
//! above without following a link, each name looked at where it lies, and
//! each symbolic link read there (`readlinkat`), never followed, its
//! target's parts walked in its place, a `..` among them back up to the
//! directory the walk came by. A part that is not a link must lie under a
//! root or be one, lie above one, or lie on the way to one as the person
//! gave it (`--roots ~/proj`, where `~/proj` is a link: the directories that
//! spelling passes, recorded at startup, and for `--roots .` those of `$PWD`
//! where it names the working directory). At the first part that is none of
//! these the path is refused, before anything below that part is looked at.
//! So each look is at a name directly in such a directory, and a path that
//! leads outside is refused alike whatever lies there, even one that would
//! lead back into a root (P5-SEC-08). A path is read when it ends under a
//! root. A tool that speaks of the entry a path names, not of what it leads
//! to (`duscope_explain`), binds it with [`Roots::bound_entry`]: there a
//! symbolic link that is the path's last part, in a directory under a root,
//! is the entry, read where it lies, and its target is never read.
//!
//! The path read is the one the walk reached, each part as `realpath` spells
//! it ([`CheckedDir::lookup`]), as the saved scans do: on macOS in the
//! spelling the volume stores, so a directory above a root may be named in
//! another case or Unicode form; on Linux as given, so there it may not. A
//! part that is not there (a file deleted since the scan), and a symbolic
//! link the system would not follow (it leads to nothing, in a loop, or past
//! [`CheckedDir::LINK_LIMIT`] links in one path), end what the walk looks at:
//! the path read is then the deepest of the client's own parts the walk
//! resolved, with the rest as written, and the parts left are judged by name
//! alone, a `..` taking off the name before it. So does a file where parts
//! follow; a link to one is then read as written. A path longer than [`MAX_PATH_BYTES`] is refused before any of
//! that: a client's message may hold hundreds of thousands of components,
//! and each costs the file system a look; the walk's looks are a few per
//! part.
//!
//! A refusal names the path as the client sent it, or as its handle names
//! it, and nothing the file system told the server about the outside: not
//! what the path resolves to, not the spelling the volume stores, not where
//! a link leads, and not whether anything is there. Every path outside the
//! roots gets the same refusal. Where it led goes to the server's log, at
//! debug level alone, for a person setting up `--roots`.
//!
//! A saved scan is named by its id or `latest`, never by an index file, so a
//! client cannot point a tool at a file outside the index directory. A saved
//! scan whose root lies under a root is visible as it is; one whose root lies
//! above a root is read at that root, as `--under` reads a subtree; any other
//! is invisible, as if it did not exist. A root is judged by its name: a
//! scan's own is canonical, and an import's is saved without `.` or `..`,
//! resolved by name, and judged by that name. One that held a `..` all the
//! same would be invisible, since by its name `<root>/../elsewhere` lies
//! under the root while it says `elsewhere`, as a path a client sends is
//! refused for a `..` ([`Roots::visibility`]).
//! So is a scan that followed symbolic links (`--follow-symlinks`), wherever
//! its root lies: below a link within its root it holds the tree the link
//! led to, which the roots may not hold ([`Roots::scan_visibility`]). With
//! `/` among the roots nothing lies outside them, and such a scan is seen as
//! any other.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use duscope_core::index::{Index, LINKED_SCANS_HINT};
use duscope_core::query::resolve::MIN_PREFIX;
use duscope_core::query::{TreeView, index_files};
use duscope_walk::{CheckedDir, Kind};

/// The longest path a client may name, in bytes: 4096, Linux's `PATH_MAX`
/// and four times macOS's. One figure, so that a call means the same on both
/// platforms. A deeper entry stays readable through the listings of a
/// directory above it. A path is held to it as named and as resolved, the
/// path a bound call reads, and a call's reads through descriptors descend
/// no longer one ([`duscope_core::live::MAX_PATH_BYTES`], the same figure).
pub const MAX_PATH_BYTES: usize = duscope_core::live::MAX_PATH_BYTES;

/// A path or scan a client may not reach, and why: the error a tool answers
/// with in place of running its verb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// `refused_path`, `scan_not_found` for a saved scan the roots hide, or
    /// the verb's own code for a call refused for another reason
    /// (`usage`, `handle_invalid`, `handle_expired`, `untrusted_index` for
    /// an index directory whose `scans` is a symbolic link).
    pub code: &'static str,
    /// One sentence.
    pub message: String,
    /// One imperative sentence naming what to do instead.
    pub hint: String,
}

impl Refusal {
    /// The refusal of a call whose saved scans cannot be listed, `error`:
    /// the index directory's `scans` is a symbolic link (`untrusted_index`,
    /// as the verbs give it), which the user, not the client, puts right.
    pub(crate) fn unlisted(error: &duscope_core::CoreError) -> Refusal {
        Refusal {
            code: "untrusted_index",
            message: error.to_string(),
            hint: LINKED_SCANS_HINT.to_owned(),
        }
    }

    fn path(message: String) -> Refusal {
        Refusal {
            code: "refused_path",
            message,
            hint: "Name a path under one of the roots, or start duscope mcp with its directory in \
                   --roots"
                .to_owned(),
        }
    }

    /// The refusal of `sent`, a path outside every root: one refusal for
    /// all of them, naming `sent` as the client sent it and nothing of what
    /// is there. A path through a link outside the roots, or through a root
    /// in a spelling it was not given in, is refused too; the hint says what
    /// makes it readable, the root given in that spelling as well. A link to
    /// a directory below a root, so given, makes it readable too: its way is
    /// recorded, though the root it names, under another, is dropped.
    fn outside(sent: &Path) -> Refusal {
        Refusal {
            code: "refused_path",
            message: format!("{} is outside the roots", sent.display()),
            hint: "Name a path under one of the roots, or start duscope mcp with its directory in \
                   --roots, spelled as the path spells it"
                .to_owned(),
        }
    }
}

/// The refusal of a path of `bytes` bytes when that is past the limit. The
/// message does not repeat the path, which may be millions of bytes long.
fn check_length(bytes: usize) -> Result<(), Refusal> {
    if bytes <= MAX_PATH_BYTES {
        return Ok(());
    }
    Err(Refusal {
        code: "refused_path",
        message: format!(
            "the path is {bytes} bytes long, past the {MAX_PATH_BYTES} a client may send"
        ),
        hint: format!("Name a path of at most {MAX_PATH_BYTES} bytes under one of the roots"),
    })
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.message, self.hint)
    }
}

/// A `--roots` directory the server cannot serve.
#[derive(Debug)]
pub struct RootError {
    /// The directory as given.
    pub path: PathBuf,
    /// What is wrong with it.
    pub source: io::Error,
}

impl fmt::Display for RootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "--roots {}: {}", self.path.display(), self.source)
    }
}

impl std::error::Error for RootError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// How a client sees a saved scan, by the scan's root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Visibility {
    /// The scan's root lies under a root (or is one): visible as it is.
    Inside,
    /// The scan's root lies above these roots: read at one of them.
    Above(Vec<PathBuf>),
    /// The scan's root shares nothing with the roots, is not absolute or
    /// holds a `..` (which no saved root does: an import's is saved
    /// without `.` or `..`), or the scan followed symbolic links:
    /// invisible.
    Hidden,
}

/// A saved scan a client named, as the roots let it see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedScan {
    /// The scan's full id.
    pub id: String,
    /// The root it was taken at.
    pub root: PathBuf,
    /// How the roots let a client read it ([`Visibility::Hidden`] never
    /// comes back from [`Roots::saved_scan`]).
    pub visibility: Visibility,
}

/// The canonical `--roots` directories, without duplicates, in order, and
/// the ways to them as given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roots {
    /// The roots that lie under no other.
    outer: Vec<PathBuf>,
    /// Every root as given, canonical, sorted, without duplicates: those
    /// under another included, which a client may not remove either.
    named: Vec<PathBuf>,
    /// The directories on the way to a root as the person gave it that lie
    /// neither under nor above one, each in the volume's spelling, sorted:
    /// where a client may name a root in the spelling it was given in.
    ways: Vec<PathBuf>,
}

impl Roots {
    /// The roots `paths` name, each canonicalised: every one must be a
    /// directory there is. A root given twice, or through a link to another,
    /// is kept once, and one under another is dropped: what it holds, the
    /// outer one holds. The directories each spelling passes on its way to its
    /// root are recorded (`Roots::way`); a relative one's from the working
    /// directory, and from `$PWD` too where it names the working directory,
    /// as a shell that reached it through a link sets it.
    pub fn new<P: AsRef<Path>>(paths: impl IntoIterator<Item = P>) -> Result<Roots, RootError> {
        let mut roots: Vec<PathBuf> = Vec::new();
        let mut given: Vec<PathBuf> = Vec::new();
        for path in paths {
            let path = path.as_ref();
            let failed = |source| RootError {
                path: path.to_owned(),
                source,
            };
            let canonical = path.canonicalize().map_err(failed)?;
            if !canonical.is_dir() {
                return Err(failed(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "not a directory",
                )));
            }
            given.push(path.to_owned());
            if !roots.contains(&canonical) {
                roots.push(canonical);
            }
        }
        roots.sort();
        let named = roots.clone();
        // Sorted, a root's ancestors among them come before it.
        let mut outer: Vec<PathBuf> = Vec::new();
        for root in roots {
            if !outer.iter().any(|kept| root.starts_with(kept)) {
                outer.push(root);
            }
        }
        let mut roots = Roots {
            outer,
            named,
            ways: Vec::new(),
        };
        let mut bases: Vec<PathBuf> = Vec::new();
        if given.iter().any(|path| path.is_relative()) {
            let cwd = std::env::current_dir().ok();
            let here = cwd
                .as_deref()
                .and_then(|cwd| CheckedDir::open(cwd).ok())
                .and_then(|dir| dir.ident().ok());
            let pwd = std::env::var_os("PWD")
                .map(PathBuf::from)
                .filter(|pwd| pwd.is_absolute());
            bases.extend(cwd);
            if let Some(pwd) = pwd.filter(|pwd| here.is_some() && roots.way(pwd).1 == here) {
                bases.push(pwd);
            }
        }
        let mut ways: Vec<PathBuf> = Vec::new();
        for path in &given {
            if path.is_absolute() {
                ways.extend(roots.way(path).0);
            } else {
                for base in &bases {
                    ways.extend(roots.way(&base.join(path)).0);
                }
            }
        }
        ways.retain(|way| {
            roots.root_of(way).is_none() && !roots.outer.iter().any(|root| root.starts_with(way))
        });
        ways.sort();
        ways.dedup();
        roots.ways = ways;
        Ok(roots)
    }

    /// The roots, canonical and sorted, none under another.
    pub fn paths(&self) -> &[PathBuf] {
        &self.outer
    }

    /// The root a tool reads when the client names no path: the one root,
    /// or `None` when there are several.
    pub fn default_path(&self) -> Option<&Path> {
        match self.outer.as_slice() {
            [root] => Some(root),
            _ => None,
        }
    }

    /// The root that holds `path`, which must be canonical.
    pub fn root_of(&self, path: &Path) -> Option<&Path> {
        self.outer
            .iter()
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.components().count())
            .map(PathBuf::as_path)
    }

    /// The path `path` names, absolute or relative to `base` (a scan's
    /// root), as the walk reads it (`Roots::walk`): refused when it holds
    /// a `..`, is relative with no base, passes a part outside the roots, or
    /// does not end under a root.
    pub fn bound_path(&self, path: &Path, base: Option<&Path>) -> Result<PathBuf, Refusal> {
        self.bind(path, base, false).map_err(|(refusal, leads)| {
            if let Some(leads) = leads {
                log_outside(path, &leads);
            }
            refusal
        })
    }

    /// [`Roots::bound_path`], for a tool that speaks of the entry `path`
    /// names, not of what it leads to: a symbolic link that is the path's
    /// last part, in a directory under a root, is that entry. The walk
    /// stands on it where it lies, in the volume's spelling, and never reads
    /// it, so where it leads, inside the roots or out, is neither read nor
    /// named. A link that is the last part anywhere else (in a directory
    /// above a root, or on the way to a root as given) is followed, as
    /// `bound_path` follows it; a link before the last part, too.
    pub fn bound_entry(&self, path: &Path, base: Option<&Path>) -> Result<PathBuf, Refusal> {
        self.bind(path, base, true).map_err(|(refusal, leads)| {
            if let Some(leads) = leads {
                log_outside(path, &leads);
            }
            refusal
        })
    }

    /// Whether [`Roots::bound_path`] binds `path`, with no base, to `to`:
    /// whether a client that sent it would be served, by the same walk and
    /// refusals, and read `to`. A path the walk takes in part by name (a
    /// part not there, such as a link removed since, and those after it)
    /// binds to that name, so it binds to `to` only where the name is `to`.
    /// Nothing is logged: the path is not a client's.
    pub fn binds_to(&self, path: &Path, to: &Path) -> bool {
        self.bind(path, None, false)
            .is_ok_and(|resolved| resolved.as_path() == to)
    }

    /// [`Roots::bound_path`], or with `entry` [`Roots::bound_entry`], each
    /// refusal with where the path led when it passed outside the roots, for
    /// the log.
    fn bind(
        &self,
        path: &Path,
        base: Option<&Path>,
        entry: bool,
    ) -> Result<PathBuf, (Refusal, Option<PathBuf>)> {
        let unlogged = |refusal: Refusal| -> (Refusal, Option<PathBuf>) { (refusal, None) };
        check_length(path.as_os_str().len()).map_err(unlogged)?;
        let shown = path.display();
        if path.components().any(|c| c == Component::ParentDir) {
            return Err(unlogged(Refusal::path(format!(
                "{shown} holds `..`, which a path a client sends may not"
            ))));
        }
        let joined = if path.is_absolute() {
            path.to_owned()
        } else if let Some(base) = base {
            base.join(path)
        } else {
            return Err(unlogged(Refusal::path(format!(
                "{shown} is relative, and there is no scan root to read it from"
            ))));
        };
        check_length(joined.as_os_str().len()).map_err(unlogged)?;
        let resolved = match self.walk(&joined, entry) {
            Ok(resolved) if self.root_of(&resolved).is_some() => resolved,
            Ok(leads) | Err(leads) => return Err((Refusal::outside(path), Some(leads))),
        };
        // A link on the way, or the system's own spelling of a root
        // (macOS's `/tmp` is `/private/tmp`), may lengthen it: what the call
        // reads is held to the same bound, and, as there, not repeated.
        // Checked once the path is known to lie inside, so a path outside
        // gets that refusal whatever its length.
        if resolved.as_os_str().len() > MAX_PATH_BYTES {
            return Err(unlogged(Refusal::path(format!(
                "the path resolves to one of {} bytes, past the {MAX_PATH_BYTES} a call reads",
                resolved.as_os_str().len()
            ))));
        }
        Ok(resolved)
    }

    /// Checks `path`, the entry a handle names and a tool may remove: it must
    /// be absolute and free of `..`, and lie under a root, its parent walked
    /// as [`Roots::bound_path`] walks a path and its last component taken as
    /// written, so a symbolic link is checked where it lies, never where it
    /// leads. A root itself is refused, one under another root included: a
    /// client may remove what lies under a root, not a root it was given.
    pub fn bound_item(&self, path: &Path) -> Result<(), Refusal> {
        check_length(path.as_os_str().len())?;
        let shown = path.display();
        if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return Err(Refusal::path(format!(
                "{shown} is not an absolute path free of `..`"
            )));
        }
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(Refusal::path(format!("{shown} is not an entry")));
        };
        let resolved = match self.walk(parent, false) {
            Ok(parent) => parent.join(name),
            Err(leads) => {
                log_outside(path, &leads.join(name));
                return Err(Refusal::outside(path));
            }
        };
        if self.named.contains(&resolved) {
            return Err(Refusal::path(format!(
                "{shown} is one of the roots: a client may remove only what lies under them"
            )));
        }
        if self.root_of(&resolved).is_none() {
            log_outside(path, &resolved);
            return Err(Refusal::outside(path));
        }
        Ok(())
    }

    /// Walks `path`, absolute, from `/`, one part at a time ([`Walk`]):
    /// each symbolic link read where it lies and its target's parts walked
    /// in its place, and each other part held to the roots before anything
    /// below it is looked at. The path read, under the rule of the module's
    /// docs; or, refused at a part outside the roots, that part and the
    /// parts left after it by name, for the log alone.
    ///
    /// Where the walk stops looking (a part that is not there, a link the
    /// system would not follow), the path read is where the walk stood at
    /// the deepest of `path`'s own parts it resolved, with the rest of them
    /// as written; the parts left, of `path` and of the links' targets, are
    /// still held to the roots, by name.
    ///
    /// With `entry`, a symbolic link that is `path`'s last part, in a
    /// directory under a root, is not followed: the walk stands on it
    /// ([`Roots::bound_entry`]).
    fn walk(&self, path: &Path, entry: bool) -> Result<PathBuf, PathBuf> {
        if !path.is_absolute() {
            return Err(path.to_owned());
        }
        let names: Vec<&OsStr> = path
            .components()
            .filter_map(|part| match part {
                Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect();
        let mut next = 0;
        let mut queue: VecDeque<(Part, Option<usize>)> = parts(path)
            .map(|part| {
                let index = matches!(part, Part::Name(_)).then(|| {
                    next += 1;
                    next - 1
                });
                (part, index)
            })
            .collect();
        // `path`'s last part, which `entry` keeps where it lies.
        let last = names.len().checked_sub(1).filter(|_| entry);
        let mut walk = Walk::new(self, true);
        // While the walk follows a link that is one of `path`'s own parts:
        // where it stood when it met the link, and the part's index.
        let mut following: Option<(PathBuf, usize)> = None;
        // Once the walk no longer looks: the path read is this one, with
        // `path`'s own parts from the index on, as written.
        let mut written: Option<(PathBuf, usize)> = None;
        while let Some((part, index)) = queue.pop_front() {
            if index.is_some() {
                following = None;
            }
            let more = !queue.is_empty();
            let follow = index.is_none() || index != last;
            let mut step = walk.step(&part, more, follow);
            if let Step::Stuck = step {
                written = written.or_else(|| {
                    following
                        .clone()
                        .or_else(|| index.map(|index| (walk.at.clone(), index)))
                });
                walk.stop();
                step = walk.step(&part, more, follow);
            }
            match step {
                // By name, nothing is stuck.
                Step::On | Step::Stuck => {}
                Step::Ends => {
                    let below = queue.front().and_then(|(_, index)| *index);
                    written = written.or_else(|| {
                        following
                            .clone()
                            .or_else(|| below.map(|index| (walk.at.clone(), index)))
                    });
                    walk.stop();
                }
                Step::Link(target) => {
                    if let Some(index) = index {
                        following = Some((walk.at.clone(), index));
                    }
                    for part in parts(&target).rev() {
                        queue.push_front((part, None));
                    }
                }
                Step::Out(name) => {
                    let mut leads = walk.at.join(name);
                    for (part, _) in queue {
                        match part {
                            Part::Top => leads.push("/"),
                            Part::Up => leads.push(".."),
                            Part::Name(name) => leads.push(name),
                        }
                    }
                    return Err(leads);
                }
            }
        }
        Ok(match written {
            Some((mut read, index)) => {
                read.extend(&names[index..]);
                read
            }
            None => walk.at,
        })
    }

    /// The way to a root as the person gave it, `path`, absolute: the
    /// directories the walk of it stands in, each in the volume's spelling,
    /// up to where it stops looking; and the device and inode of the
    /// directory it ends in, where it opened it.
    fn way(&self, path: &Path) -> (Vec<PathBuf>, Option<(u64, u64)>) {
        let mut walk = Walk::new(self, false);
        let mut passed = Vec::new();
        let mut queue: VecDeque<Part> = parts(path).collect();
        while let Some(part) = queue.pop_front() {
            match walk.step(&part, !queue.is_empty(), true) {
                Step::On => passed.push(walk.at.clone()),
                Step::Link(target) => {
                    for part in parts(&target).rev() {
                        queue.push_front(part);
                    }
                }
                Step::Ends | Step::Stuck | Step::Out(_) => return (passed, None),
            }
        }
        let end = walk
            .dir
            .as_ref()
            .filter(|_| walk.above.len() == walk.depth)
            .and_then(|dir| dir.ident().ok());
        (passed, end)
    }

    /// A scan selector a client sent in the argument `name`: `latest`, or an
    /// id prefix of at least [`MIN_PREFIX`] hex digits. Anything else, an
    /// index file's path above all, is refused, naming the argument: a
    /// client reads the saved scans in the index directory, by id.
    pub fn scan_selector<'a>(&self, name: &str, selector: &'a str) -> Result<&'a str, Refusal> {
        let is_id = selector.len() >= MIN_PREFIX
            && selector
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if selector == "latest" || is_id {
            return Ok(selector);
        }
        Err(Refusal {
            code: "refused_path",
            message: format!(
                "{name} {} is neither latest nor a scan id: a client names saved scans by id, \
                 never by an index file",
                selector.escape_debug()
            ),
            hint: "Call duscope_scans for the saved scans' ids".to_owned(),
        })
    }

    /// How a client sees the saved scan `index`: as [`Roots::visibility`]
    /// sees its root, unless the scan followed symbolic links
    /// (`--follow-symlinks`), or its options do not read as a scan's, and
    /// anything lies outside the roots ([`Roots::anything_outside`]). Such a
    /// scan is [`Visibility::Hidden`] wherever its root lies: below a link
    /// within its root it holds the tree the link led to, which the roots
    /// may not hold, and a path a client sends through that link is refused.
    /// With `/` among the roots every tree lies within them, and it is
    /// judged by its root as any other. Every route to a saved scan goes
    /// through this: an id or a prefix, a cursor, `latest` and no scan
    /// named, the listing.
    pub fn scan_visibility(&self, index: &Index) -> Visibility {
        if self.anything_outside() && followed_links(index) {
            return Visibility::Hidden;
        }
        self.visibility(index.root_path())
    }

    /// Whether anything lies outside these roots: whether none of them is
    /// `/`. A tool call's verb, confined to them, judges it alike
    /// ([`duscope_core::live::anything_outside`]).
    pub fn anything_outside(&self) -> bool {
        !self.outer.iter().any(|root| root.parent().is_none())
    }

    /// How a client sees a saved scan whose root is `scan_root`, by its root
    /// alone; [`Roots::scan_visibility`] judges a scan. A root that is not
    /// absolute or holds a `..` is [`Visibility::Hidden`], whatever the
    /// roots: the roots are compared by name, and by its name
    /// `<root>/../elsewhere` lies under the root while it says `elsewhere`.
    /// A path a client sends is refused for a `..` alike
    /// ([`Roots::bound_path`]). A scan's own root is canonical; an import's
    /// is saved without `.` or `..`, resolved by name, and judged by that
    /// name: the rule holds against a file that holds one all the same.
    pub fn visibility(&self, scan_root: &Path) -> Visibility {
        if !scan_root.is_absolute()
            || scan_root
                .components()
                .any(|part| part == Component::ParentDir)
        {
            return Visibility::Hidden;
        }
        if self.root_of(scan_root).is_some() {
            return Visibility::Inside;
        }
        let below: Vec<PathBuf> = self
            .outer
            .iter()
            .filter(|root| root.starts_with(scan_root))
            .cloned()
            .collect();
        if below.is_empty() {
            Visibility::Hidden
        } else {
            Visibility::Above(below)
        }
    }

    /// The saved scan under `index_dir` whose id starts with `prefix`, sent
    /// in the argument `name`, as the roots show it: one they hide is
    /// `scan_not_found`, as one that does not exist; a prefix two visible
    /// scans share is refused too, naming the argument.
    pub fn saved_scan(
        &self,
        index_dir: &Path,
        name: &str,
        prefix: &str,
    ) -> Result<SavedScan, Refusal> {
        let not_found = |message: String| Refusal {
            code: "scan_not_found",
            message,
            hint: "Call duscope_scans for the saved scans' ids, or duscope_scan to scan".to_owned(),
        };
        let mut found: Vec<SavedScan> = index_files(index_dir)
            .map_err(|e| Refusal::unlisted(&e))?
            .into_iter()
            .filter(|(id, _)| id.to_string().starts_with(prefix))
            .filter_map(|(id, file)| {
                hook::open();
                let index = Index::open(&file).ok()?;
                let visibility = self.scan_visibility(&index);
                (visibility != Visibility::Hidden).then(|| SavedScan {
                    id: id.to_string(),
                    root: index.root_path().to_owned(),
                    visibility,
                })
            })
            .collect();
        match found.len() {
            0 => Err(not_found(format!("no saved scan {prefix} under the roots"))),
            1 => Ok(found.remove(0)),
            n => Err(Refusal {
                code: "usage",
                message: format!("{name} {prefix:?} starts the ids of {n} saved scans"),
                hint: "Give more of the scan's id".to_owned(),
            }),
        }
    }
}

/// Whether the scan in `index` followed symbolic links, as its options
/// record (`scan_meta.options`); a scan whose options do not read as a
/// scan's is taken to have, since nothing then says what it holds.
fn followed_links(index: &Index) -> bool {
    duscope_core::rescan::options(index).map_or(true, |(options, _)| options.follow_symlinks)
}

/// Logs, at debug level alone, where `sent`, refused as outside the roots,
/// leads: what a person setting up `--roots` may need, and a client may
/// not see.
fn log_outside(sent: &Path, leads: &Path) {
    log::debug!(
        "refused {}: it leads to {}, outside the roots",
        sent.display(),
        leads.display()
    );
}

/// A part of a path, as a walk takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    /// `/`: the walk starts again from the top.
    Top,
    /// `..`: back up to the directory the walk came by.
    Up,
    /// A name.
    Name(OsString),
}

/// The parts of `path`, its `.` left out.
fn parts(path: &Path) -> impl DoubleEndedIterator<Item = Part> + '_ {
    path.components().filter_map(|part| match part {
        Component::RootDir => Some(Part::Top),
        Component::ParentDir => Some(Part::Up),
        Component::Normal(name) => Some(Part::Name(name.to_owned())),
        Component::CurDir | Component::Prefix(_) => None,
    })
}

/// What one step of a walk found.
#[derive(Debug)]
enum Step {
    /// The walk stands on the part.
    On,
    /// The part is a symbolic link the walk follows: where it leads.
    Link(PathBuf),
    /// The walk stands on the part, and can look at nothing below it: it is
    /// not a directory, and parts follow.
    Ends,
    /// The walk cannot look at the part: it is not there, or the system
    /// would not follow it, or it could not be read. It is taken by name.
    Stuck,
    /// The part, by this name, lies outside the roots.
    Out(OsString),
}

/// A walk from `/`, one part at a time, through descriptors: every look is
/// at a name directly in the directory it holds open, which it reached from
/// `/` without following a link, and each part is held to the roots before
/// anything below it is looked at ([`Walk::admits`]).
struct Walk<'r> {
    roots: &'r Roots,
    /// Whether each part is held to the roots; not on the way to a root as
    /// given, which [`Roots::way`] records.
    checked: bool,
    /// Whether it still looks; once not, it takes the parts by name.
    looking: bool,
    /// The directory it stands in, open, while it looks.
    dir: Option<CheckedDir>,
    /// Where it stands, each part in the volume's spelling.
    at: PathBuf,
    /// The names in `at`.
    depth: usize,
    /// The device and inode of each directory above `dir`, from `/` down:
    /// where a `..` must lead, or the walk stops looking.
    above: Vec<(u64, u64)>,
    /// The depth of the root `at` lies under, while it lies under one.
    inside: Option<usize>,
    /// The symbolic links it has followed.
    links: usize,
}

impl<'r> Walk<'r> {
    fn new(roots: &'r Roots, checked: bool) -> Walk<'r> {
        Walk {
            roots,
            checked,
            looking: true,
            dir: None,
            at: PathBuf::from("/"),
            depth: 0,
            above: Vec::new(),
            inside: None,
            links: 0,
        }
    }

    /// Takes the parts by name from now on.
    fn stop(&mut self) {
        self.looking = false;
        self.dir = None;
    }

    /// One step, by `part`; `more` when parts follow it; `follow` unless a
    /// symbolic link there, under a root, is to be stood on, not followed.
    fn step(&mut self, part: &Part, more: bool, follow: bool) -> Step {
        match part {
            Part::Top => self.top(),
            Part::Up => self.up(),
            Part::Name(name) => self.name(name, more, follow),
        }
    }

    /// Back to `/`, open.
    fn top(&mut self) -> Step {
        if self.looking {
            match CheckedDir::open(Path::new("/")) {
                Ok(dir) => self.dir = Some(dir),
                Err(_) => return Step::Stuck,
            }
        }
        self.at = PathBuf::from("/");
        self.depth = 0;
        self.above.clear();
        self.inside = self.roots.outer.binary_search(&self.at).ok().map(|_| 0);
        Step::On
    }

    /// Up, to the directory the walk came by: through the open directory's
    /// `..`, which must be that directory still.
    fn up(&mut self) -> Step {
        if self.depth == 0 {
            // `/..` is `/`.
            return Step::On;
        }
        if self.looking {
            let (Some(dir), Some(&came_by)) = (&self.dir, self.above.last()) else {
                return Step::Stuck;
            };
            hook::look(dir, OsStr::new(".."));
            match dir.open_parent() {
                Ok(parent) if parent.ident().is_ok_and(|ident| ident == came_by) => {
                    self.above.pop();
                    self.dir = Some(parent);
                }
                _ => return Step::Stuck,
            }
        }
        self.at.pop();
        self.depth -= 1;
        if self.inside.is_some_and(|depth| self.depth < depth) {
            self.inside = None;
        }
        Step::On
    }

    /// `name`, in the directory the walk stands in: a link is read and
    /// followed, unless `follow` is false and the walk stands under a root,
    /// where it stands on the link, unread; anything else must lie where the
    /// roots admit it, and then the walk stands on it, inside it when it is
    /// a directory and parts follow.
    fn name(&mut self, name: &OsStr, more: bool, follow: bool) -> Step {
        let Some(dir) = self.dir.as_ref().filter(|_| self.looking) else {
            if !self.admits(name) {
                return Step::Out(name.to_owned());
            }
            self.push(name);
            return Step::On;
        };
        hook::look(dir, name);
        let Ok((kind, stored)) = dir.lookup(name) else {
            return Step::Stuck;
        };
        if kind == Kind::Symlink && !follow && self.inside.is_some() {
            self.push(&stored);
            return Step::On;
        }
        if kind == Kind::Symlink {
            if self.links == CheckedDir::LINK_LIMIT {
                return Step::Stuck;
            }
            hook::look(dir, name);
            return match dir.read_link(name) {
                Ok(target) if !target.as_os_str().is_empty() => {
                    self.links += 1;
                    Step::Link(target)
                }
                _ => Step::Stuck,
            };
        }
        if !self.admits(&stored) {
            return Step::Out(stored);
        }
        // The way to a root as given ends in a directory, opened: its
        // device and inode are `$PWD`'s.
        if kind == Kind::Dir && (more || !self.checked) {
            hook::look(dir, name);
            let (Ok(Some(child)), Ok(ident)) = (dir.open_dir(name), dir.ident()) else {
                return Step::Stuck;
            };
            self.above.push(ident);
            self.dir = Some(child);
            self.push(&stored);
            return Step::On;
        }
        self.push(&stored);
        if more && kind != Kind::Dir {
            Step::Ends
        } else {
            Step::On
        }
    }

    /// Whether `name`, in the directory the walk stands in, lies where the
    /// roots admit a part: under a root or a root, above one, or on the way
    /// to one as given. Under a root, every part below is.
    fn admits(&self, name: &OsStr) -> bool {
        if !self.checked || self.inside.is_some() {
            return true;
        }
        let path = self.at.join(name);
        self.roots.root_of(&path).is_some()
            || self.roots.outer.iter().any(|root| root.starts_with(&path))
            || self.roots.ways.binary_search(&path).is_ok()
    }

    /// Stands on `name`, in the directory the walk stood in.
    fn push(&mut self, name: &OsStr) {
        self.at.push(name);
        self.depth += 1;
        if self.inside.is_none() && self.roots.outer.binary_search(&self.at).is_ok() {
            self.inside = Some(self.depth);
        }
    }
}

/// Each look a walk makes, for the tests: the directory it looks in and the
/// name it looks at, `..` for the way back up. And how many saved scans
/// [`Roots::saved_scan`] opened.
#[cfg(test)]
pub(crate) mod hook {
    use std::cell::{Cell, RefCell};
    use std::ffi::OsStr;

    use duscope_walk::CheckedDir;

    type Look = Box<dyn FnMut(&CheckedDir, &OsStr)>;

    thread_local! {
        static LOOK: RefCell<Option<Look>> = const { RefCell::new(None) };
        static OPENED: Cell<usize> = const { Cell::new(0) };
    }

    /// How many saved scans this thread has opened.
    pub(crate) fn opened() -> usize {
        OPENED.get()
    }

    pub(super) fn open() {
        OPENED.set(OPENED.get() + 1);
    }

    /// Calls `look` before each look a walk on this thread makes, until the
    /// guard is dropped.
    pub(crate) fn on_look(look: impl FnMut(&CheckedDir, &OsStr) + 'static) -> Guard {
        LOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(look)));
        Guard
    }

    /// Takes the hook away when dropped.
    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            LOOK.with(|slot| *slot.borrow_mut() = None);
        }
    }

    pub(super) fn look(dir: &CheckedDir, name: &OsStr) {
        let taken = LOOK.with(|slot| slot.borrow_mut().take());
        if let Some(mut look) = taken {
            look(dir, name);
            LOOK.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() {
                    *slot = Some(look);
                }
            });
        }
    }
}

/// Each look and each scan opened: nothing outside the tests.
#[cfg(not(test))]
mod hook {
    use std::ffi::OsStr;

    use duscope_walk::CheckedDir;

    #[inline]
    pub(super) fn look(_: &CheckedDir, _: &OsStr) {}

    #[inline]
    pub(super) fn open() {}
}

/// `path`, absolute and free of `..`, with its links resolved: the deepest
/// part that exists canonicalised, and the rest below it as written. What
/// P5-SEC-05 resolved a path by, kept for its tests; the server walks a
/// path instead ([`Roots::walk`]).
#[cfg(test)]
fn resolve(path: &Path) -> PathBuf {
    resolve_with(path, Path::canonicalize)
}

/// [`resolve`], asking `canonicalize` about each part ([`split_with`]).
#[cfg(test)]
fn resolve_with(path: &Path, canonicalize: impl FnMut(&Path) -> io::Result<PathBuf>) -> PathBuf {
    match split_with(path, canonicalize) {
        Some((mut resolved, rest)) => {
            resolved.extend(rest.components());
            resolved
        }
        // A path that gets here is not absolute.
        None => path.to_owned(),
    }
}

/// `path`, absolute, in two, asking `canonicalize` about each part: its
/// deepest part that exists, canonicalised, and the rest below it as
/// written; `None` for a path that is not absolute. A part that resolves has
/// parts above it that all do, so the deepest is found by bisection, in a
/// number of calls logarithmic in the path's components. Should the tree
/// change under the search, the parts above the one it stopped at are tried
/// in turn; `/` always canonicalises.
#[cfg(test)]
fn split_with(
    path: &Path,
    mut canonicalize: impl FnMut(&Path) -> io::Result<PathBuf>,
) -> Option<(PathBuf, &Path)> {
    let parts: Vec<&Path> = path.ancestors().collect();
    let deepest = parts.partition_point(|part| canonicalize(part).is_err());
    for part in &parts[deepest..] {
        if let (Ok(resolved), Ok(rest)) = (canonicalize(part), path.strip_prefix(part)) {
            return Some((resolved, rest));
        }
    }
    None
}

#[cfg(test)]
mod tests;
