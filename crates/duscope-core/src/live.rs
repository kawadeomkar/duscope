//! How a query reads the tree itself, beside a saved scan: by path, as a
//! command run from a shell reads it, or, for an MCP tool call, through
//! descriptors (P5-SEC-07).
//!
//! The server binds a tool call's path once, resolved, under its roots, and
//! the verb reads that path as bound. What a verb then reads of the tree at
//! it while the call runs [`checked`] (a cache marker beside a directory, a
//! `CACHEDIR.TAG`, git's files at and above the path) is read with no
//! symbolic link in any component: each directory opened one name at a time
//! from `/`, relative to the one above and without following a link
//! ([`duscope_walk::CheckedDir`]). A directory on the way swapped for a link
//! since the path was bound leads no read elsewhere: the read fails, and the
//! fact is not given.
//!
//! **One descent per call.** The directories a call opens stay open, each
//! kept by its path, within the bound below, so a call's reads of a path
//! and of its ancestors open each directory on the way once: an `explain`
//! 2,000 levels deep looks for `.git`, ignore files and cache markers at
//! every level, and each look is one call relative to a directory already
//! open, not a new descent from `/`. Once the call's cancel flag is set
//! ([`checked_until`]), a read through descriptors opens nothing more: it
//! fails at once.
//!
//! **What a file names.** git's files name others ([`crate::git`]), and a
//! client may write those in its roots. A call is confined to its roots
//! ([`confine`]), and [`leads`] finds the file such a name leads to: within
//! the roots, or not at all, where the client may have written the name.
//!
//! **Bounded.** A call keeps at most 4,096 directories, and never
//! more than a quarter of the process's soft descriptor limit: a scan the
//! call runs keeps up to half for its walk, and the rest is the walk's
//! workers' and the process's. A directory a plan holds to measure it
//! ([`hold_in`]) counts as two. When it keeps that many, it lets them all
//! go and keeps what it opens next, so what it keeps is what it reads now,
//! and a read below what it keeps opens the levels between again, the same
//! way. What the call reads is then what was at each path when the call
//! first opened it, until it lets them go: a directory renamed during the
//! call is read where the call found it. A low limit costs the reads of
//! one path time, not the answer: `explain`'s reads of a directory 2,008
//! levels down in a repository take 0.3 s under a limit of 4,096
//! descriptors, 1.6 s under 256 and 6 s under 64 (16 kept, some 57
//! directories opened a read). A plan pays it for each item, whose walk
//! up descends from `/` again each time it passes what the call keeps:
//! 100 file items in one directory 2,011 levels down take 2.4 s with the
//! call keeping 4,096, 26 s keeping 256 (a hard limit of 1,024) and 95 s
//! keeping 64 (256), where a tool call has 30 s; a plan of 10 of them
//! takes 2.6 s and 9.6 s. 100 file items each at the bottom of its own
//! branch 2,011 levels deep take 8.3 s, 36 s and 151 s, and a plan of 10
//! of them 3.2 s and 14 s.
//! Measured in release builds on an Apple M5 Pro with other builds
//! running. No read opens a directory whose path is longer than
//! [`MAX_PATH_BYTES`], the most a tool call may name: a path a repository's
//! files name (a `.git` file's `gitdir:`, `commondir`, `core.excludesFile`)
//! past it is not read, and git's lookup fails, so what a call keeps stays
//! within the bound whatever the tree holds.
//!
//! **A plan from a shell.** `clean` reads the items of a plan the same way
//! whoever asks for it (P5-SEC-10): a plan from a shell or the viewer runs in
//! a descent of its own, which keeps the directories it opens, within the same
//! bound, and leaves the rest of what its verbs read of the tree by path.
//!
//! **Gone is not changed.** A directory on the way that is not there reads
//! as nothing there ([`stat`] gives `None`); one where a symbolic link or a
//! file stands is [`Unread::Changed`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use duscope_walk::{CheckedDir, EntryStat, HeldRoot, Kind, RemoveError};

/// The longest path of a directory a checked read opens, in bytes: the most
/// a tool call may name (4,096, Linux's `PATH_MAX`). A file is read at most
/// one name past it; a path a repository's files name in a longer
/// directory is not read.
pub const MAX_PATH_BYTES: usize = 4096;

/// The most directories a call keeps open: a path of [`MAX_PATH_BYTES`] has
/// at most 2,048 components, so a call reading one and its git directory
/// stays under it.
const KEEP_MAX: usize = 4096;

/// The directories a checked call, or a plan from a shell ([`descent`]),
/// keeps open, each under the hash of its path ([`prefixes`]) seeded with
/// `seed`, drawn for the call; the directories it holds to measure them
/// ([`hold_in`]); the most it keeps; its cancel flag; whether it is a
/// checked call, whose every read of the tree goes through descriptors; and
/// the roots it is confined to ([`confine`]), with the device and inode of
/// each one's directory.
struct Chain {
    checked: bool,
    dirs: HashMap<u64, Rc<CheckedDir>>,
    seed: u64,
    held: Vec<Weak<HeldRoot>>,
    limit: usize,
    cancel: Option<Arc<AtomicBool>>,
    roots: Vec<PathBuf>,
    root_ids: Vec<((u64, u64), PathBuf)>,
}

/// The most directories a call keeps: [`KEEP_MAX`], or a quarter of the
/// soft descriptor limit when that is less.
fn keep_limit() -> usize {
    #[cfg(test)]
    if let Some(limit) = tests::LIMIT.get() {
        return limit;
    }
    duscope_walk::descriptor_limit().map_or(KEEP_MAX, |soft| KEEP_MAX.min(soft / 4))
}

thread_local! {
    /// The descent of the checked call or the plan running on this thread,
    /// if one is.
    static CHAIN: RefCell<Option<Chain>> = const { RefCell::new(None) };
}

/// A read through descriptors that could not answer.
#[derive(Debug)]
pub enum Unread {
    /// A symbolic link or a file stands at `at`, a directory on the way.
    Changed {
        /// The directory on the way that is no longer one.
        at: PathBuf,
    },
    /// `at` could not be opened or read.
    Io {
        /// Where the read failed.
        at: PathBuf,
        /// Why.
        source: io::Error,
    },
}

impl Unread {
    /// The error as an [`io::Error`]: `NotFound` for a directory on the way
    /// that is no longer one, so that a read through it reads as absent. It
    /// names no path: the caller's may be built from a file's text.
    fn into_io(self) -> io::Error {
        match self {
            Unread::Changed { .. } => io::Error::new(
                io::ErrorKind::NotFound,
                "a directory on the way is no longer one",
            ),
            Unread::Io { source, .. } => source,
        }
    }
}

/// Runs `f` with this thread's reads of the tree through descriptors, and
/// restores the mode it had after, whether `f` returns or unwinds.
pub fn checked<R>(f: impl FnOnce() -> R) -> R {
    scoped(true, None, f)
}

/// [`checked`], for a call whose `cancel` flag is set when it is cancelled
/// or runs past its deadline: once it is set, every read through
/// descriptors fails before it opens anything, kept directories or not, so
/// the verb's remaining reads end at once.
pub fn checked_until<R>(cancel: &Arc<AtomicBool>, f: impl FnOnce() -> R) -> R {
    scoped(true, Some(Arc::clone(cancel)), f)
}

/// Runs `f`, a plan, with what it reads through [`stat_in_dir`], [`stat`] and
/// [`hold_in`] read in one descent: that of the checked call it runs under,
/// or one of its own from a shell, which changes no other read of the tree
/// ([`is_checked`] stays false).
pub(crate) fn descent<R>(f: impl FnOnce() -> R) -> R {
    if seed().is_some() {
        f()
    } else {
        scoped(false, None, f)
    }
}

fn scoped<R>(checked: bool, cancel: Option<Arc<AtomicBool>>, f: impl FnOnce() -> R) -> R {
    /// Puts the outer scope's descent back when dropped.
    struct Restore(Option<Chain>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let outer = self.0.take();
            CHAIN.with(|chain| *chain.borrow_mut() = outer);
        }
    }
    let chain = Chain {
        checked,
        dirs: HashMap::new(),
        seed: RandomState::new().hash_one(0_u8),
        held: Vec::new(),
        limit: keep_limit(),
        cancel,
        roots: vec![PathBuf::from("/")],
        root_ids: Vec::new(),
    };
    let _restore = Restore(CHAIN.with(|outer| outer.borrow_mut().replace(chain)));
    f()
}

/// Whether this thread's reads of the tree go through descriptors
/// ([`checked`]).
pub fn is_checked() -> bool {
    CHAIN.with(|chain| chain.borrow().as_ref().is_some_and(|chain| chain.checked))
}

/// Confines the checked call on this thread to `roots`, resolved: what a
/// file names is then read only within them ([`leads`]). Until then the
/// whole file system is. Each root's directory is opened once here and
/// known by its device and inode too, so that a walk reaching it by another
/// spelling than the root's (a firmlink, a bind mount, a name a volume
/// folds) is within it. A file the person also reaches by a hard link, or
/// through a bind mount below a root or a second mount of the same volume,
/// cannot be known this way.
pub fn confine(roots: &[PathBuf]) {
    let ids: Vec<_> = roots
        .iter()
        .filter_map(|root| Some((open_io(root).ok()?.ident().ok()?, root.clone())))
        .collect();
    CHAIN.with(|chain| {
        if let Some(chain) = chain.borrow_mut().as_mut() {
            chain.roots = roots.to_vec();
            chain.root_ids = ids;
        }
    });
}

/// The root whose directory `dir` is, by device and inode, whatever path it
/// was reached by.
fn root_of_dir(dir: &CheckedDir) -> Option<PathBuf> {
    let id = dir.ident().ok()?;
    CHAIN.with(|chain| {
        let chain = chain.borrow();
        let ids = &chain.as_ref()?.root_ids;
        ids.iter()
            .find(|(root, _)| *root == id)
            .map(|(_, root)| root.clone())
    })
}

/// Whether `path`, absolute and free of `..` and links, is a root of the
/// checked call on this thread or lies below one: where its client may
/// write. Nothing does outside [`checked`].
pub fn within(path: &Path) -> bool {
    any_root(|root| path.starts_with(root))
}

/// Whether anything lies outside the roots of the checked call on this
/// thread: whether it was confined to roots none of which is `/`, the whole
/// file system that a call not confined reads as within ([`confine`]). With
/// `/` among them, beside others or alone, nothing does.
pub fn anything_outside() -> bool {
    CHAIN.with(|chain| {
        chain
            .borrow()
            .as_ref()
            .is_some_and(|chain| !chain.roots.iter().any(|root| root.parent().is_none()))
    })
}

fn any_root(matches: impl Fn(&Path) -> bool) -> bool {
    CHAIN.with(|chain| {
        chain
            .borrow()
            .as_ref()
            .is_some_and(|chain| chain.roots.iter().any(|root| matches(root)))
    })
}

/// The path a file's text gives, as a read through descriptors needs it:
/// the same entry's, with no link nor `..` on the way. From a shell, `path`
/// as it is.
///
/// In a checked call the way is walked one name at a time, through
/// descriptors: a link is read and its target walked in its place. Where the
/// call's client may have written the text (`theirs`), every name on the way
/// must lie within the call's roots or above one. A text of the user's own
/// may lead anywhere, until a name on the way lies within the roots, where a
/// client may have made the link found there: it then leads only within them
/// too. The first name that does not is not there, whatever is, and nothing
/// below it is looked at. A root is its directory, known by its device and
/// inode ([`confine`]), not by its spelling: a walk that reaches it by another
/// (a firmlink, a bind mount, a name a volume folds) goes on spelled as the
/// root, and so lies within it.
///
/// # Errors
///
/// `NotFound` where nothing is there, or it lies outside the roots;
/// `InvalidFilename` for a path longer than [`MAX_PATH_BYTES`]; otherwise
/// the read's. The error names no path.
pub fn leads(path: &Path, mut theirs: bool) -> io::Result<PathBuf> {
    if !is_checked() {
        return Ok(path.to_owned());
    }
    let parts = |path: &Path| -> Vec<OsString> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let path = if path.is_relative() {
        // As it is read by path.
        std::env::current_dir()?.join(path)
    } else {
        path.to_owned()
    };
    if path.as_os_str().len() > MAX_PATH_BYTES {
        return Err(too_long());
    }
    let outside = || io::Error::from(io::ErrorKind::NotFound);
    let (mut left, mut at, mut links) = (parts(&path), PathBuf::from("/"), 0);
    while let Some(name) = left.pop() {
        match name.as_bytes() {
            b"/" => at = PathBuf::from("/"),
            b"." => {}
            b".." => {
                at.pop();
            }
            _ => {
                let dir = open_io(&at)?;
                if let Some(root) = root_of_dir(&dir) {
                    at = root;
                    theirs |= within(&at);
                }
                let looked = dir.lookup(&name).and_then(|(kind, stored)| {
                    let link = kind == Kind::Symlink;
                    Ok((stored, link.then(|| dir.read_link(&name)).transpose()?))
                });
                let stored = match looked {
                    Ok((_, Some(_))) if links == CheckedDir::LINK_LIMIT => return Err(outside()),
                    Ok((_, Some(target))) => {
                        links += 1;
                        left.extend(parts(&target));
                        continue;
                    }
                    Ok((stored, None)) => stored,
                    Err(_) if theirs && !within(&at) => return Err(outside()),
                    Err(e) => return Err(e),
                };
                at.push(stored);
                theirs |= within(&at);
                if theirs && !within(&at) && !any_root(|root| root.starts_with(&at)) {
                    return Err(outside());
                }
            }
        }
    }
    if theirs && !within(&at) {
        return Err(outside());
    }
    Ok(at)
}

/// The refusal of a path longer than [`MAX_PATH_BYTES`]. Not `NotFound`: a
/// file git needs that is not read fails its lookup, where an absent one
/// would read as nothing there.
fn too_long() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidFilename,
        format!("a path past the {MAX_PATH_BYTES} bytes a checked read descends"),
    )
}

/// The directory at `dir`, absolute, without `..` and at most
/// [`MAX_PATH_BYTES`] long, opened with no link in any component: under
/// [`checked`], from the nearest directory above it the call has opened,
/// kept for the call's later reads; otherwise from `/`. `None` where a
/// directory on the way is not there.
fn open(dir: &Path) -> Result<Option<Rc<CheckedDir>>, Unread> {
    if !dir.is_absolute() || dir.components().any(|c| c == Component::ParentDir) {
        return Err(Unread::Io {
            at: dir.to_owned(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "not an absolute path without ..",
            ),
        });
    }
    if dir.as_os_str().len() > MAX_PATH_BYTES {
        return Err(Unread::Io {
            at: dir.to_owned(),
            source: too_long(),
        });
    }
    let interrupted = |at: &Path| Unread::Io {
        at: at.to_owned(),
        source: io::Error::new(io::ErrorKind::Interrupted, "the call was cancelled"),
    };
    // A stopped call reads nothing more, not even what it keeps.
    if cancelled() {
        return Err(interrupted(dir));
    }
    #[cfg(test)]
    tests::READS.set(tests::READS.get() + 1);
    // `dir` itself first, its bytes hashed as they are, in one pass: found
    // where the call keeps it and it is written as the call writes the
    // paths it keeps (no `//`, no `.`, no `/` at the end). Any other path
    // misses here and is looked up below.
    let whole = dir.as_os_str().as_bytes();
    if let Some(found) = seed().and_then(|seed| kept(fnv(seed, whole), whole)) {
        return Ok(Some(found));
    }
    // The deepest directory at or above `dir` the call keeps, and the level
    // below it: `dir` written as the call writes the paths it keeps, and
    // each of its prefixes looked up by its hash, all hashed in one pass.
    let levels: Vec<Component<'_>> = dir.components().collect();
    let written: PathBuf = levels.iter().collect();
    let prefixes = prefixes(&levels);
    let start = prefixes
        .iter()
        .enumerate()
        .rev()
        .find_map(|(at, &(key, end))| {
            kept(key, &written.as_os_str().as_bytes()[..end]).map(|found| (found, at + 1))
        });
    let key = |at: usize| prefixes.get(at).map(|&(key, _)| key);
    let (mut current, below) = if let Some(found) = start {
        found
    } else {
        #[cfg(test)]
        tests::OPENED.set(tests::OPENED.get() + 1);
        let root = CheckedDir::open(Path::new("/")).map_err(|e| match e {
            RemoveError::Io { path, source } => Unread::Io { at: path, source },
            other => Unread::Io {
                at: PathBuf::from("/"),
                source: io::Error::other(other.to_string()),
            },
        })?;
        (keep(Rc::new(root), key(0)), 1)
    };
    for (at, level) in levels.iter().enumerate().skip(below) {
        if cancelled() {
            return Err(interrupted(current.path()));
        }
        let name = level.as_os_str();
        #[cfg(test)]
        tests::OPENED.set(tests::OPENED.get() + 1);
        current = match current.open_dir(name) {
            Ok(Some(next)) => keep(Rc::new(next), key(at)),
            Ok(None) => return Ok(None),
            Err(RemoveError::Changed { path }) => return Err(Unread::Changed { at: path }),
            Err(RemoveError::Io { path, source }) => return Err(Unread::Io { at: path, source }),
            Err(other) => {
                return Err(Unread::Io {
                    at: current.path().join(name),
                    source: io::Error::other(other.to_string()),
                });
            }
        };
    }
    Ok(Some(current))
}

/// The key the call keeps the directory at each prefix of `levels` under,
/// `/` first, and where the prefix ends in the path the levels write: the
/// prefix's bytes hashed (FNV-1a from the call's seed), all of them in one
/// pass, so that looking for the nearest directory kept hashes no
/// ancestor's path again. Empty outside [`checked`].
fn prefixes(levels: &[Component<'_>]) -> Vec<(u64, usize)> {
    let Some(seed) = seed() else {
        return Vec::new();
    };
    let (mut hash, mut end) = (seed, 0);
    levels
        .iter()
        .enumerate()
        .map(|(at, level)| {
            // `/` between two names; none after `/` itself.
            let sep: &[u8] = if at > 1 { b"/" } else { b"" };
            hash = fnv(fnv(hash, sep), level.as_os_str().as_bytes());
            end += sep.len() + level.as_os_str().len();
            (hash, end)
        })
        .collect()
}

/// The checked call's seed.
fn seed() -> Option<u64> {
    CHAIN.with(|chain| chain.borrow().as_ref().map(|chain| chain.seed))
}

/// FNV-1a of `bytes`, from `hash`.
fn fnv(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The directory the call keeps under `key`, if it is the one at `path`.
fn kept(key: u64, path: &[u8]) -> Option<Rc<CheckedDir>> {
    CHAIN.with(|chain| {
        chain
            .borrow()
            .as_ref()
            .and_then(|chain| chain.dirs.get(&key))
            .filter(|dir| dir.path().as_os_str().as_bytes() == path)
            .cloned()
    })
}

/// The descriptors a directory held to measure it takes: its own, and its
/// directory's ([`CheckedDir::hold`]).
const HELD_FDS: usize = 2;

/// Keeps `dir` open under `key` for the call's later reads, under
/// [`checked`]. When the call keeps all it may, the descriptors of the
/// directories it holds ([`hold_in`]) counted, it lets every directory it
/// keeps go first: it keeps what it reads now.
fn keep(dir: Rc<CheckedDir>, key: Option<u64>) -> Rc<CheckedDir> {
    CHAIN.with(|chain| {
        if let (Some(chain), Some(key)) = (chain.borrow_mut().as_mut(), key) {
            let full =
                |chain: &Chain| chain.dirs.len() + chain.held.len() * HELD_FDS >= chain.limit;
            if full(chain) {
                chain.held.retain(|held| held.strong_count() > 0);
                if full(chain) {
                    chain.dirs.clear();
                }
            }
            chain.dirs.insert(key, Rc::clone(&dir));
            #[cfg(test)]
            tests::in_use(chain.dirs.len(), &chain.held);
        }
    });
    dir
}

/// Whether the checked call on this thread is stopped: cancelled, past its
/// deadline, or its client gone. The MCP worker sets the flag only as it
/// claims the call's stop, so the call's answer has gone or is not owed, and
/// its verb can commit nothing more: what the verb finds after goes nowhere,
/// and a verb that matches globs matches no more of them (P5-SEC-08). False
/// from a shell.
pub fn cancelled() -> bool {
    CHAIN.with(|chain| {
        chain
            .borrow()
            .as_ref()
            .and_then(|chain| chain.cancel.as_ref())
            .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
    })
}

/// The directory at `dir` through descriptors, as [`open`] opens it; an
/// error of kind `NotFound` where a directory on the way is gone, a link or
/// not a directory.
fn open_io(dir: &Path) -> io::Result<Rc<CheckedDir>> {
    match open(dir) {
        Ok(Some(dir)) => Ok(dir),
        Ok(None) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "a directory on the way is gone",
        )),
        Err(e) => Err(e.into_io()),
    }
}

/// `path`'s directory and its last name; `InvalidInput` for `/`.
fn split(path: &Path) -> io::Result<(&Path, &OsStr)> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Ok((parent, name)),
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

/// What is at `path`, absolute and without `..`, read through descriptors
/// with no link in any component and the entry itself not followed
/// ([`CheckedDir::stat`]): `None` where nothing is there, a directory on the
/// way that is gone included. Under [`checked`], through the call's
/// descent. What a verb run for an MCP tool call reads of the path it bound.
///
/// # Errors
///
/// [`Unread::Changed`] where a symbolic link or a file stands in a
/// directory's place on the way; [`Unread::Io`] where one cannot be opened
/// or the entry read.
pub fn stat(path: &Path) -> Result<Option<EntryStat>, Unread> {
    stat_in_dir(path).map(|found| found.map(|(stat, _)| stat))
}

/// An entry read through descriptors, and the directory holding it, open
/// as the call holds it (`None` for `/`, which has none).
pub type InDir = (EntryStat, Option<Rc<CheckedDir>>);

/// [`stat`], with the directory holding the entry: what a verb judges the
/// entry by, through that directory's descriptor, with nothing read by
/// path.
///
/// # Errors
///
/// As [`stat`].
pub fn stat_in_dir(path: &Path) -> Result<Option<InDir>, Unread> {
    let Ok((parent, name)) = split(path) else {
        // `/`, which no link can stand in for.
        return std::fs::symlink_metadata(path)
            .map(|meta| Some((EntryStat::from_metadata(&meta), None)))
            .map_err(|source| Unread::Io {
                at: path.to_owned(),
                source,
            });
    };
    let Some(dir) = open(parent)? else {
        return Ok(None);
    };
    match dir.stat(name) {
        Ok(stat) => Ok(Some((stat, Some(dir)))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Unread::Io {
            at: path.to_owned(),
            source,
        }),
    }
}

/// `path`, absolute and without `..`, held open through descriptors as the
/// root of a walk that must read it and nothing else
/// ([`CheckedDir::hold`]): `None` where nothing is there, a directory on the
/// way that is gone included, or for `/`, which no link can stand in for.
///
/// # Errors
///
/// As [`stat`].
pub fn hold(path: &Path) -> Result<Option<HeldRoot>, Unread> {
    let Ok((parent, name)) = split(path) else {
        return Ok(None);
    };
    let Some(dir) = open(parent)? else {
        return Ok(None);
    };
    match dir.hold(name) {
        Ok(held) => Ok(Some(held)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Unread::Io {
            at: path.to_owned(),
            source,
        }),
    }
}

/// `name` in `dir`, a directory the call opened, held open as the root of a
/// walk ([`CheckedDir::hold`]): two descriptors, which under [`checked`]
/// count against the call's share of the descriptor limit beside the
/// directories it keeps, as long as the directory is held. When a hold
/// takes the two past the share, the call lets the directories it keeps
/// go, as when it keeps one directory too many. A call holds directories
/// in at most half its share: past that the hold is refused.
///
/// # Errors
///
/// The hold's; and under [`checked`], where the call holds as many
/// directories as it may already, one of kind `Other` that says so.
pub fn hold_in(dir: &CheckedDir, name: &OsStr) -> io::Result<Arc<HeldRoot>> {
    CHAIN.with(|chain| {
        let mut chain = chain.borrow_mut();
        let Some(chain) = chain.as_mut() else {
            return dir.hold(name).map(Arc::new);
        };
        chain.held.retain(|held| held.strong_count() > 0);
        let most = chain.limit / 2 / HELD_FDS;
        if chain.held.len() >= most {
            return Err(io::Error::other(format!(
                "the call holds {most} directories open to measure them already, the most it \
                 may under this process's descriptor limit"
            )));
        }
        let held = Arc::new(dir.hold(name)?);
        chain.held.push(Arc::downgrade(&held));
        // `dir` is the caller's: letting the kept directories go leaves it
        // open.
        if chain.dirs.len() + chain.held.len() * HELD_FDS > chain.limit {
            chain.dirs.clear();
        }
        #[cfg(test)]
        tests::in_use(chain.dirs.len(), &chain.held);
        Ok(held)
    })
}

/// Whether the directory at `dir` holds an entry `name` that is not a
/// directory, read without following a link: through descriptors under
/// [`checked`], by path otherwise.
pub fn holds_file(dir: &Path, name: &str) -> bool {
    if is_checked() {
        open_io(dir)
            .and_then(|dir| dir.stat(OsStr::new(name)))
            .is_ok_and(|stat| stat.kind != Kind::Dir)
    } else {
        dir.join(name)
            .symlink_metadata()
            .is_ok_and(|meta| !meta.is_dir())
    }
}

/// Whether the directory at `dir` holds a valid `CACHEDIR.TAG`
/// ([`duscope_walk::cachedir_tag`]): through descriptors under [`checked`].
pub fn cachedir_tag(dir: &Path) -> bool {
    if is_checked() {
        open_io(dir).is_ok_and(|dir| dir.cachedir_tag())
    } else {
        duscope_walk::cachedir_tag(dir)
    }
}

/// The regular file at `path`, at most `cap` bytes
/// ([`duscope_walk::read_regular`]). Under [`checked`] it is read through
/// descriptors, and a link, in any component or as the file itself, is
/// never followed: a file that is one reads as absent (`NotFound`).
///
/// # Errors
///
/// As [`duscope_walk::read_regular`].
pub fn read_regular(path: &Path, cap: u64, follow: bool) -> io::Result<Vec<u8>> {
    if is_checked() {
        let (dir, name) = split(path)?;
        open_io(dir)?.read(name, cap)
    } else {
        duscope_walk::read_regular(path, cap, follow)
    }
}

/// What is at `path`, read through descriptors without following a link in
/// any component, the entry itself included: `None` where nothing is, or a
/// directory on the way is gone, a link or not a directory.
///
/// # Errors
///
/// What the read failed with, other than the entry's absence.
pub fn kind(path: &Path) -> io::Result<Option<Kind>> {
    match stat(path) {
        Ok(found) => Ok(found.map(|stat| stat.kind)),
        Err(Unread::Changed { .. }) => Ok(None),
        Err(Unread::Io { source, .. }) => Err(source),
    }
}

/// How many directories the checked call on this thread holds open.
#[cfg(test)]
fn kept_len() -> usize {
    CHAIN.with(|chain| chain.borrow().as_ref().map_or(0, |chain| chain.dirs.len()))
}

/// How many of them lie at or under `dir`.
#[cfg(test)]
fn kept_under(dir: &Path) -> usize {
    CHAIN.with(|chain| {
        chain.borrow().as_ref().map_or(0, |chain| {
            chain
                .dirs
                .values()
                .filter(|kept| kept.path().starts_with(dir))
                .count()
        })
    })
}

/// The most the checked call on this thread keeps.
#[cfg(test)]
fn kept_limit() -> usize {
    CHAIN.with(|chain| chain.borrow().as_ref().map_or(0, |chain| chain.limit))
}

#[cfg(test)]
pub(crate) mod tests;
