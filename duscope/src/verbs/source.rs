//! Where a list verb's rows come from: the newest saved scan that holds
//! the path, read at it, or a scan run for the verb and saved once its
//! output is out (P2-IDX-03).
//!
//! A saved scan is used only when it was taken with the options the verb
//! would scan with (excludes, `-x`, clones, links, and `--attrs full` when
//! asked), and the files of patterns it read are unchanged: one taken
//! otherwise holds another tree. `--scan` names a scan
//! outright, `--no-scan` fails where no saved scan answers, and `--no-save`
//! keeps a scan the verb runs from being saved.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use duscope_core::envelope::{Envelope, ExcludedEntry, ScanBlock, VolumeEntry, Warning};
use duscope_core::index::{Index, IndexVolume, ScanId, index_path, older_major};
use duscope_core::interchange::import;
use duscope_core::live::{self, Unread};
use duscope_core::query::{
    self, Resolved, ScanQuery, ScanSelector, SizeKind, Subtree, TreeView, clock, index_files,
    resolve_scan, short_id, timegrammar,
};
use duscope_core::rescan;
use duscope_core::resolve::resolve_path;
use duscope_core::{CoreError, TimedOut};
use duscope_mcp::roots::Visibility;
use duscope_walk::{AtimeUpdates, Attrs, EntryStat, HeldRoot};

use super::scan::{self, Scanned};
use super::treemap::shell_quote;
use super::{Exit, Failure, WITH_FULL_ATTRS};
use crate::cli::{AttrsArg, IndexArgs, WalkArgs};
use crate::out::{Output, iso8601, thousands};

/// `--max-age` when neither the flag nor the configuration sets it.
const DEFAULT_MAX_AGE: &str = "7d";

/// The excluded directories a list verb's envelope names at most: the
/// first, in the scan's order, of those within the path it read. The
/// warning `excluded_truncated` counts the others (decision E).
pub const LISTED_EXCLUDED: usize = 20;

/// Where a verb's rows come from.
#[derive(Debug)]
pub enum Source {
    /// A scan run for the verb, and the id and index directory it is saved
    /// under (`None` under `--no-save`, without an index directory, where
    /// the save found no room ([`not_saved`]), or when the caller saves it
    /// itself once its output is out).
    Fresh {
        /// The scan.
        scanned: Box<Scanned>,
        /// Its id and the index directory, where it is saved.
        save: Option<(ScanId, PathBuf)>,
        /// `index_not_saved`, where the scan was to be saved and is not.
        not_saved: Option<Warning>,
    },
    /// A saved scan, read at the entry the verb is about.
    Saved {
        /// The scan.
        index: Box<Index>,
        /// The entry the verb is about.
        base: u32,
        /// The directories under it the scan could not read.
        unreadable: u64,
        /// `stale_index`, when the scan is older than `--max-age`.
        stale: Option<Warning>,
    },
}

/// The source `walk`'s path and `index_args` ask for, from the saved scans
/// under `index_dir`, the command's ([`super::index_dir`]), for a command
/// that reads its files of patterns nowhere else ([`scan::PatternFiles`]).
pub fn source(
    walk: &WalkArgs,
    index_args: &IndexArgs,
    index_dir: Option<&Path>,
) -> Result<Source, Failure> {
    source_reading(walk, index_args, index_dir, &scan::PatternFiles::default())
}

/// [`source`], reading the command's files of patterns into `files`, once
/// whether each saved scan's check or the scan run reads them first.
pub fn source_reading(
    walk: &WalkArgs,
    index_args: &IndexArgs,
    index_dir: Option<&Path>,
    files: &scan::PatternFiles,
) -> Result<Source, Failure> {
    let max_age = index_args.max_age.as_deref().unwrap_or(DEFAULT_MAX_AGE);
    let max_age_ns = timegrammar::parse_age(max_age)
        .map_err(|e| Failure::new(Exit::Usage, "usage", format!("--max-age {e}")))?;
    let selector = match &index_args.scan {
        Some(text) => selector(text, "--scan", "scan_id")?,
        None => ScanSelector::Latest,
    };
    // A scan named by id, `latest` named, and `--no-scan`, which reads
    // nothing but a saved scan, need the index directory: refused before
    // anything is read. An index file needs none, though without one it is
    // outside it, so --trust must name it; latest unasked finds nothing
    // without one, and the verb scans.
    let looked = match index_dir {
        None if index_args.scan.is_none() && !index_args.no_scan => None,
        _ => Some(looked_in(&selector, index_dir)?),
    };
    let now = scan::now(walk)?;
    // The working directory, only where a path needs it: a relative path
    // or file of patterns, or the saved scan asked for ([`selector_paths`]).
    let cwd = super::working_dir_for(
        walk.path
            .as_deref()
            .into_iter()
            .chain(selector_paths(
                &selector,
                &index_args.trust,
                walk.path.is_none(),
            ))
            .chain(scan::named_files(walk)),
    )?;
    let path = walk.path.as_ref().map(|p| real_path(&cwd, p));
    if let Some(looked) = looked {
        let q = ScanQuery {
            index_dir: looked,
            path: path.as_deref(),
            cwd: &cwd,
            max_age_ns,
            now,
            trust: &index_args.trust,
        };
        let resolved = resolve_saved(&selector, &q, |index| usable(walk, index, files))
            .map_err(resolve_failure("--scan", "scan_id"))?;
        if let Some(r) = resolved {
            // A scan named by its file is named by it again: the command run
            // again reads it with no scan, where its id may name nothing in
            // the index directory.
            if !matches!(selector, ScanSelector::File(_)) {
                let at = match &path {
                    Some(path) => path.clone(),
                    None if matches!(selector, ScanSelector::Latest) => cwd.clone(),
                    None => r.index.root_path().to_owned(),
                };
                super::answering_from(r.index.meta().scan_id.as_str(), &at);
            }
            let stale = r.stale.then(|| stale_index(&r.index, max_age));
            let unreadable = r
                .index
                .unreadable_dirs(r.base, r.index.node(r.base).last_id);
            return Ok(Source::Saved {
                index: Box::new(r.index),
                base: r.base,
                unreadable,
                stale,
            });
        }
    }
    if index_args.no_scan {
        // Only `latest` misses here: a scan `--scan` names is found or fails
        // above. It takes only a scan with this command's scan options, and
        // the files of patterns they name unchanged since it read them; one
        // `--scan` names is read whatever they were.
        let shown = path.as_deref().unwrap_or(&cwd).display().to_string();
        let files = if scan::scan_options(walk, &[]).files().next().is_some() {
            " and unchanged files of patterns"
        } else {
            ""
        };
        let message = format!(
            "no saved scan holds {shown} that was taken with this command's scan \
             options{files}, and --no-scan forbids scanning it{}",
            older_skipped(looked)
        );
        let hint = format!(
            "Run duscope scans {shown} to list its saved scans and name one with --scan, or \
             drop --no-scan"
        );
        return Err(Failure::new(Exit::NotFound, "scan_not_found", message).hint(hint));
    }
    let scanned = scan::scan_reading(walk, &[], files)?;
    // Saved before the verb prints anything, so that its output carries the
    // id the scan is saved under, or `index_not_saved` where it is not.
    let (save, not_saved) = match (index_dir, index_args.no_save) {
        (_, true) => (None, None),
        (None, false) => (None, Some(not_saved(None, super::NO_INDEX_DIR))),
        (Some(dir), false) => match save_first(&scanned, walk, dir)? {
            Ok(id) => (Some((id, dir.to_owned())), None),
            Err(cause) => (None, Some(not_saved(Some(dir), &cause))),
        },
    };
    if let Some((id, _)) = &save {
        super::answering_from(id.as_str(), &scanned.root);
    }
    Ok(Source::Fresh {
        scanned: Box::new(scanned),
        save,
        not_saved,
    })
}

/// The bonus save of a scan run for a verb that reads it (`top`, `tree`,
/// `by-type`, `stale`, `caches`, `summary`, `render`, `view`, `export`,
/// `query`), under `dir`, before the verb's output: the id the scan is
/// saved under, a fresh one where the one drawn names a saved scan by now.
/// A save the index directory had no room or no leave for ([`no_room`])
/// leaves the scan unsaved, the verb answering from it with
/// `index_not_saved`: the failure's message, `Ok(Err(..))`. Any other
/// failure is the verb's, before it printed anything: `index_write_failed`
/// with [`SAVE_HINT`], `untrusted_index` for a linked `scans`, or Ctrl-C's.
/// An explicit save (`scan --save`, `rescan`, `import`, `duscope_scan`)
/// is never this one: it fails `index_write_failed` for every cause.
fn save_first(
    scanned: &Scanned,
    walk: &WalkArgs,
    dir: &Path,
) -> Result<Result<ScanId, String>, Failure> {
    let id = scan::scan_id(scanned, dir)?;
    match scan::write_index(scanned, walk, &[], &id, dir) {
        Ok(saved) => {
            // An MCP tool's scan is the server's to remove; a person's
            // never is.
            if super::mcp::running_call().is_some() {
                super::scans::mark_served(dir, &saved);
            }
            Ok(Ok(saved))
        }
        Err(failure) if failure.code == "index_write_failed" && no_room(&failure.message) => {
            log::info!("the scan is not saved: {}", failure.message);
            Ok(Err(failure.message))
        }
        Err(failure) => Err(scan::save_hint(failure, SAVE_HINT)),
    }
}

/// Whether a failed save, `message` its failure's, failed for want of room
/// or of leave to write: the last `(os error N)` of the message an error of
/// the system's whose number [`unsaved_error`] takes, or `SQLite`'s
/// `SQLITE_FULL`, a write that found the volume full. A write `SQLite` made
/// that failed otherwise (`EDQUOT` among them) reads `disk I/O error`, with
/// no number: it stays `index_write_failed`.
fn no_room(message: &str) -> bool {
    if message.contains("database or disk is full") {
        return true;
    }
    let Some((_, after)) = message.rsplit_once("(os error ") else {
        return false;
    };
    after
        .strip_suffix(')')
        .and_then(|n| n.parse().ok())
        .is_some_and(unsaved_error)
}

/// Whether the system's error `errno`, from a save, leaves the scan unsaved
/// for the verb to answer from ([`save_first`]): the volume full (`ENOSPC`),
/// the quota spent (`EDQUOT`), the volume read-only (`EROFS`), or no leave
/// to write in the index directory (`EACCES`, `EPERM`). Any other is a
/// failure.
fn unsaved_error(errno: i32) -> bool {
    use std::io::ErrorKind;
    matches!(
        std::io::Error::from_raw_os_error(errno).kind(),
        ErrorKind::StorageFull
            | ErrorKind::QuotaExceeded
            | ErrorKind::ReadOnlyFilesystem
            | ErrorKind::PermissionDenied
    )
}

/// `index_not_saved`: the scan run for the verb is not saved, in `dir` for
/// `cause` (a failed save's message, [`save_first`]), or for want of an
/// index directory (`dir` `None`, `cause` why there is none). The verb
/// answers from the scan all the same, `scan.id` null.
fn not_saved(dir: Option<&Path>, cause: &str) -> Warning {
    let verb = super::running_verb();
    let (message, hint) = match dir {
        Some(dir) => (
            format!(
                "the scan was not saved in the index directory {}: {cause}",
                dir.display()
            ),
            format!(
                "Run duscope {verb} with --index-dir naming a writable directory to save the \
                 scan, or with --no-save"
            ),
        ),
        None => (
            format!("the scan was not saved: {cause}"),
            format!(
                "Run duscope {verb} with --index-dir naming a directory to save the scan, or \
                 with --no-save"
            ),
        ),
    };
    Warning {
        code: "index_not_saved",
        message,
        count: None,
        hint: Some(hint),
    }
}

/// The index directory the saved scan `selector` names is looked for in:
/// `index_dir`. With none, an index file is outside every index directory,
/// so only `--trust` lets it be read (`""`, which no file is inside), and a
/// verb whose index files are all named needs none; an id prefix or
/// `latest`, which only an index directory can answer, is the refusal of a
/// verb that needs one ([`super::no_index_dir`]).
pub(super) fn looked_in<'a>(
    selector: &ScanSelector,
    index_dir: Option<&'a Path>,
) -> Result<&'a Path, Failure> {
    match (index_dir, selector) {
        (Some(dir), _) => Ok(dir),
        (None, ScanSelector::File(_)) => Ok(Path::new("")),
        (None, ScanSelector::Prefix(_) | ScanSelector::Latest) => {
            Err(super::no_index_dir(super::running_verb()))
        }
    }
}

/// The paths the saved scan `selector` names reads from the working
/// directory where they are relative ([`super::working_dir_for`]): an index
/// file, and `trust`, the `--trust` files it is checked against; for
/// `latest` with no path given (`no_path`), `.`, since it looks for the
/// working directory; none for an id prefix.
pub(super) fn selector_paths<'a>(
    selector: &'a ScanSelector,
    trust: &'a [PathBuf],
    no_path: bool,
) -> impl Iterator<Item = &'a Path> {
    let (file, here) = match selector {
        ScanSelector::File(file) => (Some(file.as_path()), false),
        ScanSelector::Latest => (None, no_path),
        ScanSelector::Prefix(_) => (None, false),
    };
    let trusted = file.is_some().then_some(trust).into_iter().flatten();
    here.then_some(Path::new("."))
        .into_iter()
        .chain(file)
        .chain(trusted.map(PathBuf::as_path))
}

/// `given`, a path the command line named, as the verb reads it: absolute,
/// its symbolic links resolved, as from a shell. A verb run for an MCP tool
/// call ([`super::mcp::bound_roots`]) reads it as the server bound it,
/// absolute and resolved already: the one resolution the roots were checked
/// on is the one the verb reads (P5-SEC-07). Resolving it again would read
/// whatever a link put in a directory's place since leads to.
pub(super) fn real_path(cwd: &Path, given: &Path) -> PathBuf {
    if super::mcp::bound_roots().is_some() {
        cwd.join(given)
    } else {
        resolve_path(cwd, given).real
    }
}

/// [`resolve_scan`], as a verb resolves `--scan`. For an MCP tool call the
/// candidates are the saved scans the call's roots show
/// ([`Roots::scan_visibility`](duscope_mcp::roots::Roots::scan_visibility):
/// a scan of a directory under a root or above one, that followed no
/// symbolic link): `latest` chooses among them in its order and by its
/// `usable` and entered rules, and none there is `Ok(None)` as with no scan
/// at all; a scan named by id or file that the roots hide is
/// `scan_not_found`, as one that does not exist. A hidden scan is reached by
/// no selector (P5-SEC-07).
pub(super) fn resolve_saved(
    selector: &ScanSelector,
    q: &ScanQuery<'_>,
    usable: impl Fn(&Index) -> bool,
) -> Result<Option<Resolved>, CoreError> {
    let Some(roots) = super::mcp::bound_roots() else {
        return resolve_scan(selector, q, usable);
    };
    let shown = |index: &Index| roots.scan_visibility(index) != Visibility::Hidden;
    match resolve_scan(selector, q, |index| shown(index) && usable(index))? {
        Some(resolved) if !shown(&resolved.index) => Err(CoreError::ScanNotFound(format!(
            "no saved scan {} under the roots",
            resolved.index.meta().scan_id
        ))),
        resolved => Ok(resolved),
    }
}

/// The entry at `path`, absolute, read now through descriptors: each
/// directory on the way opened from `/` without following a link, the entry
/// read without following one ([`duscope_core::live::stat`]), so what is
/// read is the object at the path itself, never one a link leads to. `None`
/// where the entry is not there, or a directory on the way is gone. What a
/// verb run for an MCP tool call reads of the tree at the path the server
/// bound (P5-SEC-07).
///
/// # Errors
///
/// `path_changed` where a directory on the way is no longer a directory (a
/// symbolic link or a file in its place); `permission_denied` or `io_error`
/// where one cannot be opened or the entry read.
pub(super) fn live_stat(path: &Path) -> Result<Option<EntryStat>, Failure> {
    live::stat(path).map_err(|e| unread(path, e))
}

/// `path`, absolute, held open through descriptors as the root of a walk
/// that must read it and nothing else ([`duscope_core::live::hold`]): how a
/// verb run for an MCP tool call walks the path the server bound. `None`
/// where the entry is not there, or for `/`.
///
/// # Errors
///
/// As [`live_stat`].
pub(super) fn live_hold(path: &Path) -> Result<Option<HeldRoot>, Failure> {
    live::hold(path).map_err(|e| unread(path, e))
}

#[cfg(test)]
thread_local! {
    /// What a test does to the tree between a bound verb's first read of it
    /// and the rest ([`between_reads`]).
    pub(super) static BETWEEN_READS: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Where a test changes the tree under a verb run for an MCP tool call:
/// after `explain` first reads the bound path, and after `scan` holds its
/// root, before the walk; and under a scan from a shell, after it resolves
/// its root, before it holds it. Nothing outside the tests.
pub(super) fn between_reads() {
    #[cfg(test)]
    if let Some(change) = BETWEEN_READS.with(|hook| hook.borrow_mut().take()) {
        change();
    }
}

/// The failure of a read through descriptors of `path`.
fn unread(path: &Path, error: Unread) -> Failure {
    match error {
        Unread::Changed { at } => Failure::new(
            Exit::Runtime,
            "path_changed",
            format!(
                "{} is no longer the path it was: a symbolic link or a file stands in the \
                 place of {}, a directory",
                path.display(),
                at.display()
            ),
        )
        .hint("Name the path again as it is now")
        // The path names what stands there now, which a second read reads
        // again: the path itself must change.
        .not_retryable(),
        Unread::Io { source, .. } => path_failure(path, &source),
    }
}

/// The failure of a read of `path`, the path the command names, that
/// failed with `error`: one answer for each kind, whichever verb or tool
/// read it, its hint naming that verb or tool. std reads EPERM as it reads
/// EACCES, on both platforms. The read did not follow a symbolic link in
/// the path's place (an `lstat`, a hold); [`followed_failure`] answers for
/// one that did.
pub(super) fn path_failure(path: &Path, error: &std::io::Error) -> Failure {
    failure(path, error, Last::Kept)
}

/// [`path_failure`] for a read that followed a symbolic link in the path's
/// place, as `stat` does.
pub(super) fn followed_failure(path: &Path, error: &std::io::Error) -> Failure {
    failure(path, error, Last::Followed)
}

/// [`path_failure`], the read having kept or followed `last`.
fn failure(path: &Path, error: &std::io::Error, last: Last) -> Failure {
    let unread = || cannot_read(path, error);
    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => missing_path(path),
        std::io::ErrorKind::PermissionDenied => denied(path),
        // A path longer than a lookup by path takes (past macOS's 1,024
        // bytes), or one with a name longer than the system takes: read
        // again a directory at a time, and answered for what is there, as
        // a shorter path is, whichever verb read it.
        std::io::ErrorKind::InvalidFilename => reread_failure(path, error, reread(path, last)),
        // A path spelled with `..`, which a read through descriptors does
        // not take ([`live::stat`]): looked up by path, the system
        // resolving `..`, and answered for what is there, as the same path
        // without `..` is. Not under an MCP tool call, which takes no `..`
        // and reads by path nothing it did not bind.
        std::io::ErrorKind::InvalidInput if has_dot_dot(path) && !live::is_checked() => {
            match std::fs::symlink_metadata(path) {
                Err(e) if e.kind() != std::io::ErrorKind::InvalidInput => failure(path, &e, last),
                // There, and refused for its `..` on every run.
                _ => unread().not_retryable(),
            }
        }
        // A loop of symbolic links in the path's place or on the way to it
        // (ELOOP) is followed the same way on every run, as a tool call
        // finds a link there on every call: a link must change.
        kind if a_link_loop(kind) => unread().not_retryable(),
        _ => unread(),
    }
}

/// `io_error` for `path`, which a read failed with `error`.
fn cannot_read(path: &Path, error: &std::io::Error) -> Failure {
    Failure::new(
        Exit::Runtime,
        "io_error",
        format!("cannot read {}: {error}", path.display()),
    )
    .hint(format!("Check the path, then {} again", super::run_again()))
}

/// `permission_denied` for `path`, which this user may not read.
fn denied(path: &Path) -> Failure {
    Failure::new(
        Exit::Permission,
        "permission_denied",
        format!("permission denied reading {}", path.display()),
    )
    .hint(denied_hint("a path"))
}

/// Whether `path` names a `..`.
fn has_dot_dot(path: &Path) -> bool {
    path.components()
        .any(|part| part == std::path::Component::ParentDir)
}

/// The failure of `path`, which a read refused as too long (`error`), by
/// what [`reread`] found there.
fn reread_failure(path: &Path, error: &std::io::Error, found: Reread) -> Failure {
    match found {
        Reread::Nothing => missing_path(path),
        Reread::Failed(e) if e.kind() == std::io::ErrorKind::PermissionDenied => denied(path),
        // A name longer than the system takes, or a directory past what a
        // read a directory at a time descends, is refused the same way on
        // every run: the path itself must change.
        Reread::Failed(e) if e.kind() == std::io::ErrorKind::InvalidFilename => {
            cannot_read(path, error).not_retryable().hint(LIMITS)
        }
        // Too long for a lookup by path, which the system refuses on every
        // run, whatever is there.
        Reread::There | Reread::Links | Reread::Failed(_) => {
            cannot_read(path, error).not_retryable()
        }
    }
}

/// A root a lookup by path refused as too long (`error`: past macOS's
/// 1,024 bytes, or Linux's 4,095) that is a symbolic link, answered as a shorter root link of
/// the same kind, followed a directory at a time ([`reread`]): one that
/// leads nowhere, or under a file, is missing; one under a directory this
/// user cannot search, denied; a loop, a runtime error. One that leads to
/// an entry, which a shorter root link would have scanned, is
/// `path_changed`, not retryable: a scan follows no link it could not look
/// up by path, so every run meets the same link. `Ok` where the root is no
/// symbolic link, or cannot be read through descriptors: the walk answers
/// for it.
pub(super) fn long_root_link(
    root: &Path,
    given: &Path,
    error: &std::io::Error,
) -> Result<(), Failure> {
    match live::stat(root) {
        Ok(Some(found)) if found.kind == duscope_walk::Kind::Symlink => {}
        _ => return Ok(()),
    }
    Err(match reread(root, Last::Followed) {
        Reread::Nothing => missing(format!("{} is a symbolic link to nothing", given.display())),
        Reread::There => Failure::new(
            Exit::Runtime,
            "path_changed",
            format!(
                "{} is a symbolic link whose path is longer than a lookup by path takes, which a \
                 scan does not follow there: nothing was scanned",
                given.display()
            ),
        )
        .hint("Name the directory the link leads to")
        .not_retryable(),
        found => reread_failure(given, error, found),
    })
}

/// The hint of a path, or a name in it, longer than the system takes.
const LIMITS: &str = "Name a path of at most 4,096 bytes, each name at most 255 bytes";

/// Whether the read that failed followed a symbolic link in the path's
/// place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    /// Not: an `lstat`, or a hold, which speaks of the link itself.
    Kept,
    /// Followed, as `stat` does.
    Followed,
}

/// What [`reread`] finds at a path.
enum Reread {
    /// An entry, where every symbolic link on the way and in the path's
    /// place leads.
    There,
    /// Nothing: a directory on the way, or the entry, is not there, or a
    /// file stands where a directory on the way would be.
    Nothing,
    /// More symbolic links than a lookup by path follows; in an MCP tool
    /// call, any.
    Links,
    /// A read failed.
    Failed(std::io::Error),
}

/// What is at `path`, which a lookup by path refused as too long, read a
/// directory at a time with no link followed ([`live::stat_in_dir`]), from
/// `/` or the working directory: the directory holding the entry within
/// [`live::MAX_PATH_BYTES`] (`InvalidFilename` past them, as
/// [`live::stat`] refuses it). Each symbolic link on the way is followed as
/// a lookup by path follows it, up to the system's limit
/// ([`duscope_walk::CheckedDir::LINK_LIMIT`]), and one in the path's place
/// where the read that failed followed it (`last`); `..` goes back up the
/// directories read, once the one it leaves is found searchable. Only to
/// tell what failed: what a verb reads, and the walk, which follows no
/// link, are left as they are. In an MCP tool call, whose paths are bound
/// with no link on the way, under the call's reads, a link is followed
/// nowhere.
fn reread(path: &Path, last: Last) -> Reread {
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        match std::env::current_dir() {
            Ok(dir) => dir.join(path),
            Err(e) => return Reread::Failed(e),
        }
    };
    if path
        .parent()
        .is_some_and(|dir| dir.as_os_str().len() > live::MAX_PATH_BYTES)
    {
        return Reread::Failed(std::io::Error::new(
            std::io::ErrorKind::InvalidFilename,
            "a directory past the bytes a read a directory at a time descends",
        ));
    }
    if live::is_checked() {
        follow(&path, 0, last)
    } else {
        // Each directory read kept for the next part's read.
        live::checked(|| follow(&path, duscope_walk::CheckedDir::LINK_LIMIT, last))
    }
}

/// A name looked up in a directory to learn whether this user can search
/// it: any name needs that, there or not, and `..`, the one the system
/// looks up, is none a read through descriptors takes.
const ANY_NAME: &str = "...";

/// [`reread`] of `path`, absolute, following at most `limit` symbolic
/// links, and one in the path's place where `last` says so.
fn follow(path: &Path, limit: usize, last: Last) -> Reread {
    let mut at = PathBuf::from("/");
    let mut left: Vec<OsString> = path
        .components()
        .rev()
        .map(|part| part.as_os_str().to_owned())
        .collect();
    let mut links = 0;
    while let Some(name) = left.pop() {
        match name.as_bytes() {
            b"/" => at = PathBuf::from("/"),
            b"." => {}
            // The system looks `..` up in the directory it leaves, which
            // this user must be able to search, as for any name in it.
            b".." => {
                if at.parent().is_some()
                    && let Err(Unread::Io { source, .. }) = live::stat_in_dir(&at.join(ANY_NAME))
                    && source.kind() == std::io::ErrorKind::PermissionDenied
                {
                    return Reread::Failed(source);
                }
                at.pop();
            }
            _ => {
                let next = at.join(&name);
                match live::stat_in_dir(&next) {
                    Ok(None) => return Reread::Nothing,
                    // The link the path names, which the read that failed
                    // spoke of: there.
                    Ok(Some((found, _)))
                        if found.kind == duscope_walk::Kind::Symlink
                            && left.is_empty()
                            && last == Last::Kept =>
                    {
                        return Reread::There;
                    }
                    Ok(Some((found, Some(dir)))) if found.kind == duscope_walk::Kind::Symlink => {
                        if links == limit {
                            return Reread::Links;
                        }
                        links += 1;
                        match dir.read_link(&name) {
                            Ok(target) => left.extend(
                                target
                                    .components()
                                    .rev()
                                    .map(|part| part.as_os_str().to_owned()),
                            ),
                            Err(e) => return Reread::Failed(e),
                        }
                    }
                    // A file where a directory on the way would be
                    // (ENOTDIR).
                    Ok(Some((found, _)))
                        if found.kind != duscope_walk::Kind::Dir && !left.is_empty() =>
                    {
                        return Reread::Nothing;
                    }
                    Ok(Some(_)) => at = next,
                    Err(Unread::Io { source, .. }) => return Reread::Failed(source),
                    // A directory just read that is no longer one.
                    Err(Unread::Changed { .. }) => {
                        return Reread::Failed(std::io::Error::other(
                            "a directory on the way changed",
                        ));
                    }
                }
            }
        }
    }
    Reread::There
}

/// `scan_not_found`: nothing is at `path`, the path the command names (or
/// a file stands where a directory on the way to it would).
pub(super) fn missing_path(path: &Path) -> Failure {
    missing(format!("{} does not exist", path.display()))
}

/// `scan_not_found` for a path the command names, `message` saying why
/// nothing is there.
pub(super) fn missing(message: String) -> Failure {
    Failure::new(Exit::NotFound, "scan_not_found", message).hint(format!(
        "Check the path, or {} without one",
        super::run_again()
    ))
}

/// The hint of `what` (a path, a directory), which this user may not read:
/// the verb, or under an MCP tool call the tool, on another, or run by one
/// who may.
fn denied_hint(what: &str) -> String {
    if super::mcp::running_call().is_some() {
        format!(
            "{} on {what} you can read, or ask the person who runs the server to run it as a \
             user who can read the path",
            upper_first(&super::run_again())
        )
    } else {
        format!(
            "{} on {what} you can read, or as a user who can read it",
            upper_first(&super::run_again())
        )
    }
}

/// Who named a file the command reads, which decides what a file that is
/// not there, or not a file of its kind, answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Named<'a> {
    /// A flag, such as `--exclude-from`: a usage error.
    Flag(&'a str),
    /// The configuration: the file `--config` or `DUSCOPE_CONFIG` names, or
    /// one a key of it names. A usage error, which the configuration's hint
    /// goes with.
    Configuration,
    /// The configuration's default file, which nothing on the command line
    /// names: as [`Named::Configuration`], and `--config none` leaves it
    /// unread.
    DefaultConfiguration,
    /// The verb, as the input it reads (`import FILE`): a file that could
    /// not be read, which a rerun does not read either.
    Input,
    /// A saved scan, as a file it was taken with that a rescan reads again
    /// (its `[caches] extra`): no flag or configuration of this command
    /// names it, so a usage error with the hint given here, about the saved
    /// scan, reported as the flags and the configuration in force ask.
    Saved(&'a str),
}

/// The failure of a read of `file`, a file the command line or the
/// configuration names (`named`), that failed with `error`; `message` says
/// so in the words of the caller. One answer for each kind of failure,
/// whichever flag or verb named the file: denied, `permission_denied` with
/// the `chmod` that lets it be read ([`chmod_hint`]); not there, or not a
/// file of its kind (a directory, a FIFO, a socket or a device, past its
/// cap, not UTF-8), or a path no read gets to (a name too long, a loop of
/// symbolic links), as `named` says; anything else, `io_error`, which a
/// later run may not meet.
pub(crate) fn named_file_failure(
    named: Named<'_>,
    file: &Path,
    message: String,
    error: &std::io::Error,
) -> Failure {
    use std::io::ErrorKind;

    let kind = error.kind();
    if kind == ErrorKind::PermissionDenied {
        let otherwise = match named {
            Named::DefaultConfiguration => "or run duscope with --config none",
            _ => "or rerun duscope as a user who can read it",
        };
        return Failure::new(Exit::Permission, "permission_denied", message)
            .hint(chmod_hint(file, "u+r", otherwise));
    }
    let absent = matches!(
        kind,
        ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::IsADirectory
    );
    let refused = matches!(
        kind,
        ErrorKind::InvalidInput
            | ErrorKind::FileTooLarge
            | ErrorKind::InvalidData
            | ErrorKind::InvalidFilename
    ) || a_link_loop(kind)
        || (!absent && not_a_file(file));
    match named {
        Named::Flag(flag) if absent || refused => {
            Failure::new(Exit::Usage, "usage", message).hint(format!(
                "Check the file {flag} names, then {} again",
                super::run_again()
            ))
        }
        Named::Configuration | Named::DefaultConfiguration if absent || refused => {
            Failure::new(Exit::Usage, "usage", message).hint(crate::cli::CONFIG_HINT)
        }
        Named::Saved(hint) if absent || refused => {
            Failure::new(Exit::Usage, "usage", message).hint(hint)
        }
        Named::Input if absent || refused => Failure::new(Exit::Runtime, "io_error", message)
            .hint("Check the file's path")
            .not_retryable(),
        _ => Failure::new(Exit::Runtime, "io_error", message).hint(format!(
            "{} again once the file can be read",
            upper_first(&super::run_again())
        )),
    }
}

/// The hint of `file`, which this user was denied: where its own entry can
/// be looked at, its mode refused the read, and the `chmod` of `access`
/// lets its owner read it; where a directory above it cannot be searched,
/// the lookup refused it, and the hint names that directory and the
/// `chmod u+x` that lets its owner search it. `otherwise` ends the hint.
/// Told apart once the read has failed ([`closed_above`]), never before a
/// read.
pub(super) fn chmod_hint(file: &Path, access: &str, otherwise: &str) -> String {
    match closed_above(file) {
        Some(dir) => {
            let dir = shell_quote(&dir.display().to_string());
            format!(
                "The directory {dir} above the file cannot be searched: run chmod u+x {dir} \
                 where it is yours, {otherwise}"
            )
        }
        None => format!(
            "Run chmod {access} {} where it is yours, {otherwise}",
            shell_quote(&file.display().to_string())
        ),
    }
}

/// The directory above `file` that this user may not search, where a read
/// of `file` was refused by its lookup rather than by its own mode: a stat
/// of the file, refused too, then of each directory above it, nearest
/// first, until one's own entry can be looked at, which is the one whose
/// search was refused. Where `file` is a symbolic link, whose own entry can
/// be looked at, the lookup refused was of where it leads: that path is
/// walked up instead. `None` where the file's own entry can be looked at
/// and it is no link, or no directory above it is found to be the one; and
/// in an MCP tool call, whose reply names neither the file nor where it
/// lies (P5-SEC-08), and which looks nothing up by path for it.
fn closed_above(file: &Path) -> Option<PathBuf> {
    use std::io::ErrorKind;

    if live::is_checked() {
        return None;
    }
    match std::fs::metadata(file) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {}
        _ => return None,
    }
    // Each link of a chain is looked at in turn: a loop fails the stat
    // above with ELOOP, which ends it.
    if std::fs::symlink_metadata(file).is_ok() {
        let target = std::fs::read_link(file).ok()?;
        let led = match file.parent() {
            Some(dir) => dir.join(target),
            None => target,
        };
        return closed_above(&led);
    }
    for dir in file.ancestors().skip(1) {
        // A relative path's last directory above it: the working one.
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        match std::fs::metadata(dir) {
            Ok(_) => return Some(dir.to_owned()),
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {}
            Err(_) => return None,
        }
    }
    None
}

/// Whether `file` is a socket or a device, whose open failed: not a file of
/// its kind, as a FIFO or a directory is not, whichever reader met it (one
/// that checks the type first refuses it itself; one that opens first meets
/// the open's error, a socket's EOPNOTSUPP on macOS and ENXIO on Linux).
/// Asked once the read has failed, never before one. In an MCP tool call
/// looked at through descriptors, no link followed, as the call reads.
fn not_a_file(file: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;

    if live::is_checked() {
        return live::stat(file).ok().flatten().is_some_and(|found| {
            matches!(
                found.kind,
                duscope_walk::Kind::Socket | duscope_walk::Kind::Char | duscope_walk::Kind::Block
            )
        });
    }
    std::fs::metadata(file).is_ok_and(|found| {
        let kind = found.file_type();
        kind.is_socket() || kind.is_char_device() || kind.is_block_device()
    })
}

/// Whether `kind` is `ELOOP`'s: a symbolic link on the way to a file or a
/// path, or in its place, leads round to itself or through too many others,
/// as it will on the next run. Read through descriptors, as a tool call
/// reads a table the configuration names, no such link is followed and the
/// file reads as absent: for a named file, a usage error either way.
/// `ErrorKind::FilesystemLoop` is not stable on the toolchain duscope
/// builds with, so the kind is told by its name.
fn a_link_loop(kind: std::io::ErrorKind) -> bool {
    format!("{kind:?}") == "FilesystemLoop"
}

/// `text` with its first letter upper case, to start a hint.
fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Whether `index` is a scan, which `latest` may name, rather than a tree
/// `import` read from another tool's file, which describes another machine
/// or another time and is read only where `--scan` names it.
pub fn scanned(index: &Index) -> bool {
    index.meta().source == "scan"
}

/// What the message of a lookup that found no saved scan adds where
/// `index_dir` holds saved scans of an older index version, which this
/// duscope cannot read (an earlier release saved them): how many the
/// directory holds, in parentheses after the message; else nothing. The
/// count is the directory's, not the lookup's: a scan this duscope cannot
/// read says nothing of its root, so whether it could have held the path is
/// not known. The lookup itself passes over every file it cannot read, so
/// this one reads each again, as only a failure does. Under an MCP tool call
/// nothing: the roots cannot place such a scan, and a count of them would
/// tell a client of scans of any tree, outside the roots too.
pub(super) fn older_skipped(index_dir: Option<&Path>) -> String {
    if super::mcp::bound_roots().is_some() {
        return String::new();
    }
    let count = index_dir
        .and_then(|dir| index_files(dir).ok())
        .unwrap_or_default()
        .iter()
        .filter(|(_, file)| {
            matches!(
                Index::open(file),
                Err(CoreError::IndexVersion { found, .. }) if older_major(&found)
            )
        })
        .count();
    match count {
        0 => String::new(),
        1 => " (the index directory holds 1 saved scan of an older index version, which this \
              duscope cannot read)"
            .to_owned(),
        n => format!(
            " (the index directory holds {n} saved scans of an older index version, which this \
             duscope cannot read)"
        ),
    }
}

/// [`reusable_reading`], for a command that reads its files of patterns
/// nowhere else: kept for tests.
#[cfg(test)]
pub fn reusable(
    walk: &WalkArgs,
    excludes: &[String],
    age: &str,
    index_dir: Option<&Path>,
) -> Result<Option<Source>, Failure> {
    reusable_reading(
        walk,
        excludes,
        age,
        index_dir,
        &scan::PatternFiles::default(),
    )
}

/// The newest saved scan of exactly `walk`'s path, taken with its options
/// and `excludes`, that finished within `age`: what `scan --reuse` prints in
/// place of scanning. `None` when there is none, or no index directory to
/// look in. The files of patterns are read into `files`, the command's,
/// which the scan run in its place takes them from.
pub fn reusable_reading(
    walk: &WalkArgs,
    excludes: &[String],
    age: &str,
    index_dir: Option<&Path>,
    files: &scan::PatternFiles,
) -> Result<Option<Source>, Failure> {
    let age_ns = timegrammar::parse_age(age)
        .map_err(|e| Failure::new(Exit::Usage, "usage", format!("--reuse {e}")))?;
    let Some(dir) = index_dir else {
        return Ok(None);
    };
    let now = scan::now(walk)?;
    let given = walk.path.as_deref().unwrap_or(Path::new("."));
    let cwd = super::working_dir_for(std::iter::once(given).chain(scan::named_files(walk)))?;
    let path = real_path(&cwd, given);
    let q = ScanQuery {
        index_dir: dir,
        path: Some(&path),
        cwd: &cwd,
        max_age_ns: age_ns,
        now,
        trust: &[],
    };
    let fresh = |index: &Index| {
        index.root_path() == path
            && now.saturating_sub(index.meta().finished_at) <= age_ns
            && usable_with(walk, excludes, index, files)
    };
    let resolved = resolve_saved(&ScanSelector::Latest, &q, fresh).map_err(core_failure)?;
    Ok(resolved.map(|r| {
        let unreadable = r
            .index
            .unreadable_dirs(r.base, r.index.node(r.base).last_id);
        Source::Saved {
            index: Box::new(r.index),
            base: r.base,
            unreadable,
            stale: None,
        }
    }))
}

/// Whether `index` holds the tree a scan with `walk`'s options would: the
/// same excludes, filesystems, clone and link handling, and the attributes
/// the verb may ask for, and the same files of patterns, unchanged since it
/// read them, their bytes as `files` (the command's) holds them; a scan,
/// never an import.
fn usable(walk: &WalkArgs, index: &Index, files: &scan::PatternFiles) -> bool {
    usable_with(walk, &[], index, files)
}

/// [`usable`], for a scan that leaves out `excludes` besides.
pub(super) fn usable_with(
    walk: &WalkArgs,
    excludes: &[String],
    index: &Index,
    files: &scan::PatternFiles,
) -> bool {
    if !scanned(index) {
        return false;
    }
    let content = |options: &str| {
        let mut value = serde_json::from_str::<Json>(options).ok();
        if let Some(Json::Object(map)) = &mut value {
            map.remove("threads");
            map.remove("size_kind");
            // What a rescan checks the scan against, not how it read.
            for key in [
                "full_read_started_at",
                "path_ctimes",
                "option_files",
                "option_file_sha256",
            ] {
                map.remove(key);
            }
        }
        value
    };
    let attrs = walk.attrs == AttrsArg::Basic || index.attrs() == Attrs::Full;
    // The files the options name hold the patterns the scan left out only
    // while each is the file it read, unchanged, as a rescan checks them: one
    // edited, replaced or gone since holds others, which a scan run now reads.
    // Its stamp first, then its bytes, as the scan took them: a file written
    // again within its stamp's tick keeps the stamp. A scan that holds no
    // digest of a file (an earlier build's), or names a descriptor
    // (`/dev/stdin`), whose bytes no later run can be held to, is told
    // before any is read. The bytes come from the command's table, which the
    // scan run in the saved scan's place takes them from too.
    let files_unchanged = || {
        rescan::options(index).is_ok_and(|(options, _)| {
            let baseline = rescan::baseline(index);
            rescan::changed_file(&options, &baseline).is_none()
                && rescan::unhashed_file(&options, &baseline).is_none()
                && scan::option_file_sha256(&options, files) == baseline.option_file_sha256
        })
    };
    attrs
        && content(&scan::saved_options(walk, excludes)) == content(&index.meta().options)
        && files_unchanged()
}

/// A JSON value as its text spells it. `serde_json`'s own `Value`, with the
/// `raw_value` feature this build turns on, reads an object whose first key
/// is that crate's private raw-value token as the JSON the key's string
/// holds, so a saved scan's options could read as other options than the
/// file holds; this type reads every object as the keys and values it
/// holds. Numbers compare as `serde_json`'s.
#[derive(Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<Json>),
    Object(std::collections::BTreeMap<String, Json>),
}

impl<'de> serde::Deserialize<'de> for Json {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Json, D::Error> {
        deserializer.deserialize_any(JsonVisitor)
    }
}

/// [`Json`]'s visitor.
struct JsonVisitor;

impl<'de> serde::de::Visitor<'de> for JsonVisitor {
    type Value = Json;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Json, E> {
        Ok(Json::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Json, E> {
        Ok(Json::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Json, E> {
        Ok(Json::Number(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Json, E> {
        Ok(serde_json::Number::from_f64(v).map_or(Json::Null, Json::Number))
    }

    fn visit_str<E>(self, v: &str) -> Result<Json, E> {
        Ok(Json::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Json, E> {
        Ok(Json::String(v))
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Json::Array(items))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
        let mut object = std::collections::BTreeMap::new();
        while let Some((key, value)) = map.next_entry::<String, Json>()? {
            object.insert(key, value);
        }
        Ok(Json::Object(object))
    }
}

/// Of a saved scan's options, what its scan block says: whether the scan
/// stayed on its root's mount. Read as a struct of its own, which
/// `serde_json` reads by its keys alone, never as a `Value` ([`Json`] says
/// why).
#[derive(Debug, Default, serde::Deserialize)]
struct Confinement {
    #[serde(default)]
    one_file_system: bool,
}

/// `stale_index`: the saved scan finished longer ago than `--max-age`.
pub(super) fn stale_index(index: &Index, max_age: &str) -> Warning {
    let meta = index.meta();
    Warning {
        code: "stale_index",
        message: format!(
            "the saved scan {} finished {}, longer ago than --max-age {max_age}",
            meta.scan_id,
            iso8601(meta.finished_at)
        ),
        count: None,
        hint: Some(format!(
            "Run duscope scan --save {} to measure the tree again",
            index.root_path().display()
        )),
    }
}

/// How a verb that reads one saved scan and never scans finds it:
/// `explain`'s and `clean`'s.
pub(super) struct Lookup {
    /// `--max-age`, as given or the default.
    pub(super) max_age: String,
    max_age_ns: i64,
    now: i64,
    /// The command's index directory ([`super::index_dir`]), if it has
    /// one.
    pub(super) dir: Option<PathBuf>,
    /// `--trust`.
    trust: Vec<PathBuf>,
}

impl Lookup {
    /// From the verb's `--max-age`, hidden `--test-now` and `--trust`.
    pub(super) fn new(
        max_age: Option<&str>,
        test_now: Option<&str>,
        trust: &[PathBuf],
        index_dir: Option<&Path>,
    ) -> Result<Lookup, Failure> {
        let max_age = max_age.unwrap_or(DEFAULT_MAX_AGE).to_owned();
        let max_age_ns = timegrammar::parse_age(&max_age)
            .map_err(|e| Failure::new(Exit::Usage, "usage", format!("--max-age {e}")))?;
        let now = match test_now {
            Some(text) => timegrammar::parse_date(text)
                .map(|date| date.ns)
                .map_err(|e| Failure::new(Exit::Usage, "usage", format!("--test-now {e}")))?,
            None => clock::now(),
        };
        Ok(Lookup {
            max_age,
            max_age_ns,
            now,
            dir: index_dir.map(Path::to_owned),
            trust: trust.to_vec(),
        })
    }

    /// `selector`, which the command names (`--scan`, `--errors`, a
    /// handle's scan id), where it can be looked for: with no index
    /// directory, an id prefix or `latest` is refused ([`looked_in`])
    /// before anything is read, and an index file is not.
    pub(super) fn named(&self, selector: ScanSelector) -> Result<ScanSelector, Failure> {
        looked_in(&selector, self.dir.as_deref())?;
        Ok(selector)
    }

    /// The saved scan `selector` names for `path`: `None` when latest finds
    /// none. Without an index directory, latest the command did not name
    /// has nothing to find; one it named, or a prefix, is refused
    /// ([`Lookup::named`]); an index file needs none, though without one it
    /// is outside it, so --trust must name it.
    pub(super) fn resolve(
        &self,
        selector: &ScanSelector,
        [argument, tool_argument]: [&str; 2],
        path: Option<&Path>,
    ) -> Result<Option<Resolved>, Failure> {
        let dir = match (&self.dir, selector) {
            (None, ScanSelector::Latest) => return Ok(None),
            (dir, selector) => looked_in(selector, dir.as_deref())?,
        };
        // The working directory, where the scan asked for reads it.
        let cwd = super::working_dir_for(selector_paths(selector, &self.trust, path.is_none()))?;
        let q = ScanQuery {
            index_dir: dir,
            path,
            cwd: &cwd,
            max_age_ns: self.max_age_ns,
            now: self.now,
            trust: &self.trust,
        };
        resolve_saved(selector, &q, scanned).map_err(resolve_failure(argument, tool_argument))
    }
}

impl Source {
    /// The index file the scan is in; `None` for a scan not saved.
    pub fn index_file(&self) -> Option<PathBuf> {
        match self {
            Source::Saved { index, .. } => Some(index.file().to_owned()),
            Source::Fresh {
                save: Some((id, dir)),
                ..
            } => Some(index_path(dir, id)),
            Source::Fresh { save: None, .. } => None,
        }
    }

    /// The rows' view: the arena, or the saved scan at the path.
    pub fn view(&self) -> Box<dyn TreeView + '_> {
        match self {
            Source::Fresh { scanned, .. } => Box::new(scanned.view()),
            Source::Saved { index, base, .. } => Box::new(Subtree::new(index.as_ref(), *base)),
        }
    }

    /// Whether the directory at `dir`, above the rows' root, holds a file
    /// `name`: the saved scan's answer where it holds `dir`, else the
    /// filesystem's.
    pub fn holds_file(&self, dir: &Path, name: &str) -> bool {
        match self {
            Source::Fresh { .. } => query::fs_holds_file(dir, name),
            Source::Saved { index, .. } => query::holds_file(index, dir, name),
        }
    }

    /// The id of the saved scan the rows come from, or of the one a scan
    /// run for the verb is saved as; `None` where it is not saved.
    pub fn scan_id(&self) -> Option<String> {
        match self {
            Source::Fresh { save, .. } => save.as_ref().map(|(id, _)| id.to_string()),
            Source::Saved { index, .. } => Some(index.meta().scan_id.to_string()),
        }
    }

    /// When the scan started, Unix nanoseconds.
    pub fn started_ns(&self) -> i64 {
        match self {
            Source::Fresh { scanned, .. } => scanned.started_ns,
            Source::Saved { index, .. } => index.meta().started_at,
        }
    }

    /// The scan an incremental scan updated.
    pub fn parent_scan_id(&self) -> Option<String> {
        match self {
            Source::Fresh { .. } => None,
            Source::Saved { index, .. } => index
                .meta()
                .parent_scan_id
                .as_ref()
                .map(ToString::to_string),
        }
    }

    /// The directories under the path the scan could not read, and the
    /// entries they listed but could not examine.
    pub fn errors_under(&self) -> u64 {
        match self {
            Source::Fresh { scanned, .. } => {
                scanned.summary.unreadable_dirs + scanned.summary.entry_errors
            }
            Source::Saved { index, base, .. } => {
                index.errors_under(*base, index.node(*base).last_id)
            }
        }
    }

    /// Whether the rows' root is the scan's own root.
    pub fn at_root(&self) -> bool {
        match self {
            Source::Fresh { .. } => true,
            Source::Saved { base, .. } => *base == 0,
        }
    }

    /// Directories under the path the scan could not read.
    pub fn unreadable_dirs(&self) -> u64 {
        match self {
            Source::Fresh { scanned, .. } => scanned.summary.unreadable_dirs,
            Source::Saved { unreadable, .. } => *unreadable,
        }
    }

    /// What the scan could not read under the path, for `partial_read` and
    /// `--strict`: the directories, and the entries they listed but it could
    /// not examine ([`Source::errors_under`] is the two together).
    pub fn partial_read(&self) -> scan::PartialRead {
        let dirs = self.unreadable_dirs();
        scan::PartialRead {
            dirs,
            entries: self.errors_under().saturating_sub(dirs),
            protected: None,
        }
    }

    /// Fails with `index_corrupt` when a read of a saved scan failed after
    /// the file opened: the rows would be missing or empty.
    pub fn check(&self) -> Result<(), Failure> {
        match self {
            Source::Saved { index, .. } => match index.failure() {
                Some(message) => Err(core_failure(CoreError::IndexCorrupt {
                    file: index.file().display().to_string(),
                    message,
                    budget_cut: index.budget_cut(),
                })),
                None => Ok(()),
            },
            Source::Fresh { .. } => Ok(()),
        }
    }

    /// Whether [`Source::check`] fails: a read of a saved scan failed after
    /// the file opened, and from then on every entry reads as empty. No
    /// query: what a writer asks after each row it builds.
    pub fn failed(&self) -> bool {
        match self {
            Source::Saved { index, .. } => index.failed(),
            Source::Fresh { .. } => false,
        }
    }

    /// When the scan finished, Unix nanoseconds.
    pub fn finished_ns(&self) -> i64 {
        match self {
            Source::Fresh { scanned, .. } => scanned.finished_ns,
            Source::Saved { index, .. } => index.meta().finished_at,
        }
    }

    /// The scan block: the scan's root, options, times and totals; its
    /// volumes and excluded directories within the path read, the first
    /// `listed` excluded directories when set (a list verb's,
    /// [`LISTED_EXCLUDED`]); a saved scan's id, or the id a fresh one is
    /// saved under.
    pub fn scan_block(&self, walk: &WalkArgs, size: SizeKind, listed: Option<usize>) -> ScanBlock {
        match self {
            Source::Fresh { scanned, save, .. } => {
                let mut block = scan::scan_block(scanned, walk, size, listed);
                block.id = save.as_ref().map(|(id, _)| id.to_string());
                block
            }
            Source::Saved { index, base, .. } => read_block(index, &[*base], size, listed),
        }
    }

    /// Every volume the scan met, as `scan.volumes` names them, where the
    /// scan block names only those within the path read: a saved scan read
    /// below its root. `None` where the block names every one.
    pub fn every_volume(&self) -> Option<Vec<VolumeEntry>> {
        match self {
            Source::Saved { index, base, .. } if *base != 0 => {
                Some(index.volumes().iter().map(volume_entry).collect())
            }
            _ => None,
        }
    }

    /// The one line for people: the total under the path, its counts, and
    /// how the scan was had: run now (and the id it is saved as), or read
    /// from a saved scan.
    pub fn footer(&self, block: &ScanBlock, output: &Output) -> String {
        match self {
            Source::Fresh { scanned, save, .. } => {
                let footer = scan::footer(block, scanned, output);
                match save {
                    Some((id, dir)) => format!("{footer}, saved as {}", short_id(dir, id.as_str())),
                    None => footer,
                }
            }
            Source::Saved { index, .. } => {
                let root = self.view().node(0);
                let total = if block.size_kind == "apparent" {
                    root.apparent
                } else {
                    root.allocated
                };
                let id = index.meta().scan_id.as_str();
                let dir = index_dir_of(index.file(), id);
                // UTC to the minute, with its `Z`: the same time in every
                // zone, saying which (`2026-12-23 05:27Z`).
                let finished = iso8601(index.meta().finished_at);
                let minute = finished.get(..16).unwrap_or(&finished).replace('T', " ");
                format!(
                    "{} {} · {} files · {} dirs · saved scan {} from {minute}Z",
                    output.units.size(total),
                    block.size_kind,
                    thousands(root.file_count),
                    thousands(root.dir_count),
                    dir.map_or_else(|| id.to_owned(), |dir| short_id(dir, id)),
                )
            }
        }
    }

    /// The scan's warnings, the path's for `upper_bound` and
    /// `dataless_present`; and `stale_index`. `clones_unavailable` warns when this verb asked for
    /// `--clones`, as a fresh scan does. A scan run for the verb that is not
    /// saved adds `index_not_saved`, after the scan's own.
    pub fn warnings(&self, walk: &WalkArgs) -> Vec<Warning> {
        match self {
            Source::Fresh {
                scanned,
                save,
                not_saved,
            } => {
                // Saved before the output, or not at all: a hint that takes
                // the scan again names the scan saved, or saves one.
                let file = save
                    .as_ref()
                    .map(|(id, dir)| (id.as_str(), index_path(dir, id)));
                let saved = file.as_ref().map(|(id, file)| (*id, file.as_path()));
                let mut warnings = scan::warnings_saved(scanned, saved);
                warnings.extend(not_saved.clone());
                warnings
            }
            Source::Saved {
                index, base, stale, ..
            } => {
                // What a scan of the path would have met: of the volumes
                // within it, as `scan.volumes` names them, those not entered
                // (each mounted at or under it), and the automount points
                // under it; the directories in it.
                let view = self.view();
                let volumes = index.volumes();
                let within = volumes_within(index, &volumes, &[*base]);
                let mounts_excluded = volumes
                    .iter()
                    .zip(&within)
                    .filter(|&(v, &kept)| kept && !v.entered)
                    .count() as u64;
                let mounts = scan::Mounts {
                    volumes: mounts_excluded,
                    automount_points: view.automount_points(0),
                };
                // A rescan of the whole tree takes the saved scan again; a
                // tree `import` read is scanned and saved.
                let partial = self.partial_read().over(&*view, || {
                    let saved =
                        scanned(index).then(|| (index.meta().scan_id.as_str(), index.file()));
                    scan::Retake::of(index.root_path(), saved)
                });
                // The entries that vanished under the path: the whole scan's
                // at its root; below it, the folders' count, where the file
                // keeps one.
                let vanished = match *base {
                    0 => index.meta().vanished_count,
                    base => index
                        .vanished_under(base, index.node(base).last_id)
                        .unwrap_or(index.meta().vanished_count),
                };
                let mut warnings = scan::quality_warnings(partial, mounts, vanished);
                warnings.extend(scan::clones_unavailable(
                    walk.clones && index.meta().clones_unavailable,
                ));
                warnings.extend(scan::upper_bound(view.node(0).upper_bound));
                warnings.extend(scan::dataless_present(view.dataless(0)));
                warnings.extend(stale.clone());
                warnings
            }
        }
    }

    /// `atime_unreliable`, for files judged by their access times over
    /// `age` nanoseconds, as `judged` judged them.
    pub fn atime_unreliable(&self, age: i64, judged: super::query::Judged) -> Option<Warning> {
        match self {
            Source::Fresh { scanned, .. } => {
                super::query::atime_unreliable(scanned.arena.volumes(), age, judged)
            }
            Source::Saved { index, .. } => {
                super::query::lagging_atime(
                    index.volumes().into_iter().filter(|v| v.entered).map(|v| {
                        super::query::Entered {
                            mount_point: lossy(&v.mount_point),
                            read_only: v.read_only,
                            options: v.options,
                            atime_updates: v.atime_updates,
                        }
                    }),
                    age,
                    judged,
                )
            }
        }
    }

    /// The devices of the volumes the scan entered where only the first
    /// read after a change moves the access times, for `stale --atime`.
    pub fn first_read(&self) -> Vec<u64> {
        let first_read = Some(AtimeUpdates::FirstRead);
        let mut devices: Vec<u64> = match self {
            Source::Fresh { scanned, .. } => scanned
                .arena
                .volumes()
                .iter()
                .filter(|v| v.entered() && v.atime_updates == first_read)
                .map(|v| v.dev)
                .collect(),
            Source::Saved { index, .. } => index
                .volumes()
                .iter()
                .filter(|v| v.entered && v.atime_updates == first_read)
                .map(|v| v.dev)
                .collect(),
        };
        devices.sort_unstable();
        devices.dedup();
        devices
    }
}

/// A source as an index file, for the verbs that read one (`query`,
/// `export`): a saved scan as it is; a scan run for the verb as it was
/// saved ([`source`]), or one not saved written in a scratch directory that
/// goes when this does.
#[derive(Debug)]
pub struct Indexed {
    /// The index.
    pub index: Box<Index>,
    /// The entry the verb is about.
    pub base: u32,
    /// The scan for people: `saved scan 3f9a`, `saved as 3f9a`, `not saved`.
    pub label: String,
    /// The scratch directory, after the index so it goes after it.
    _scratch: Scratch,
}

/// A scratch directory, removed when this goes.
#[derive(Debug)]
struct Scratch(Option<PathBuf>);

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(dir) = &self.0
            && let Err(e) = std::fs::remove_dir_all(dir)
        {
            log::warn!("cannot remove {}: {e}", dir.display());
        }
    }
}

/// The hint of a scan run for a verb that cannot be saved in the index
/// directory, for a save that failed otherwise than [`no_room`] says
/// ([`scan::save_hint`]): a refused one keeps its own.
const SAVE_HINT: &str = "Rerun with --no-save, or with --index-dir naming a writable directory";

/// The hint of a scan run for a verb that cannot be written to a scratch
/// directory.
const SCRATCH_HINT: &str = "Rerun without --no-save, or with --index-dir";

impl Source {
    /// The source as an index (see [`Indexed`]); `walk` and `excludes`
    /// are the fresh scan's, for its saved options, and `verb` names the
    /// directory of an index not kept. A fresh scan not saved is written
    /// before the verb prints anything, so a failed write is the verb's
    /// failure, as any other, with the error envelope under `--json`.
    pub fn indexed(
        self,
        verb: &str,
        walk: &WalkArgs,
        excludes: &[String],
    ) -> Result<Indexed, Failure> {
        match self {
            Source::Saved { index, base, .. } => {
                let id = index.meta().scan_id.as_str();
                let dir = index_dir_of(index.file(), id);
                let short = dir.map_or_else(|| id.to_owned(), |dir| short_id(dir, id));
                Ok(Indexed {
                    index,
                    base,
                    label: format!("saved scan {short}"),
                    _scratch: Scratch(None),
                })
            }
            Source::Fresh {
                save: Some((id, dir)),
                ..
            } => {
                let index = Index::open(&index_path(&dir, &id)).map_err(core_failure)?;
                Ok(Indexed {
                    index: Box::new(index),
                    base: 0,
                    label: format!("saved as {}", short_id(&dir, id.as_str())),
                    _scratch: Scratch(None),
                })
            }
            Source::Fresh {
                scanned,
                save: None,
                ..
            } => {
                let dir = scratch_dir(&std::env::temp_dir(), verb, draw)?;
                let scratch = Scratch(Some(dir.clone()));
                // On a failure below, `scratch` goes, and its directory.
                let id = scan::scan_id(&scanned, &dir)?;
                let id = scan::write_index(&scanned, walk, excludes, &id, &dir)
                    .map_err(|failure| scan::save_hint(failure, SCRATCH_HINT))?;
                let index = Index::open(&index_path(&dir, &id)).map_err(core_failure)?;
                Ok(Indexed {
                    index: Box::new(index),
                    base: 0,
                    label: "not saved".to_owned(),
                    _scratch: scratch,
                })
            }
        }
    }
}

/// The index directory `file`, saved scan `id`'s file, lies in, where it
/// is in the `scans/<id>.db` layout of one; `None` for a file elsewhere
/// (one `--trust` named), whose grandparent is no index directory: its
/// scans are not listed for a short id, nor its privacy checked.
fn index_dir_of<'a>(file: &'a Path, id: &str) -> Option<&'a Path> {
    let in_layout = file.file_name() == Some(OsStr::new(&format!("{id}.db")))
        && file.parent().and_then(Path::file_name) == Some(OsStr::new("scans"));
    file.parent().and_then(Path::parent).filter(|_| in_layout)
}

/// A new directory, the owner's only, for the index of a scan not to be
/// kept (`--no-save`, or no index directory) under `temp`, the temporary
/// directory: `duscope-<verb>-` and 16 hex digits from `random`, the
/// system's random source ([`draw`]), so that no other user of a shared
/// temporary directory can make the name first and leave the verb without
/// one. A name taken already is drawn again, a few times.
fn scratch_dir(
    temp: &Path,
    verb: &str,
    mut random: impl FnMut() -> std::io::Result<u64>,
) -> Result<PathBuf, Failure> {
    let failed = |e: std::io::Error| {
        Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot make a directory for the scan's index: {e}"),
        )
        .hint(SCRATCH_HINT)
    };
    let mut tries = 0;
    loop {
        let dir = temp.join(format!("duscope-{verb}-{:016x}", random().map_err(failed)?));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < SCRATCH_TRIES => {
                tries += 1;
            }
            Err(e) => return Err(failed(e)),
        }
    }
}

/// How many more names [`scratch_dir`] draws where the first is taken.
const SCRATCH_TRIES: u32 = 4;

/// 64 bits from the system's random source.
fn draw() -> std::io::Result<u64> {
    duscope_core::index::random_bytes().map(u64::from_ne_bytes)
}

/// The scan block of a saved scan read whole: every volume, every
/// excluded directory.
pub(super) fn saved_block(index: &Index, size: SizeKind) -> ScanBlock {
    read_block(index, &[0], size, None)
}

/// The scan block of a saved scan read at `bases`, the entries its answer
/// is about: the volumes and excluded directories within them (every one
/// where a base is the root), the volumes by path and by device
/// ([`volumes_within`]). `listed` caps the excluded directories at the
/// first in the scan's order (its ids: pre-order, siblings bytewise) before
/// any path is spelled, and the block counts the others in
/// `excluded_unlisted`.
pub(super) fn read_block(
    index: &Index,
    bases: &[u32],
    size: SizeKind,
    listed: Option<usize>,
) -> ScanBlock {
    let meta = index.meta();
    let root = index.node(0);
    let options: Confinement = serde_json::from_str(&meta.options).unwrap_or_default();
    let volumes = index.volumes();
    let root_path = index.root_path();
    let whole = bases.contains(&0);
    let ranges: Vec<(u32, u32)> = bases
        .iter()
        .map(|&base| (base, index.node(base).last_id))
        .collect();
    let within: Vec<(u32, &'static str)> = index
        .excluded()
        .into_iter()
        .filter(|(id, _)| {
            whole
                || ranges
                    .iter()
                    .any(|&(first, last)| (first..=last).contains(id))
        })
        .collect();
    let shown = listed.map_or(within.len(), |cap| cap.min(within.len()));
    let mut excluded: Vec<(Vec<u8>, &'static str)> = within[..shown]
        .iter()
        .map(|&(id, reason)| (query::abs_path(index, id), reason))
        .collect();
    excluded.sort();
    let kept = volumes_within(index, &volumes, bases);
    ScanBlock {
        id: Some(meta.scan_id.to_string()),
        root: root_path.to_string_lossy().into_owned(),
        root_as_given: as_given(&meta.root_as_given, root_path),
        started_at: iso8601(meta.started_at),
        finished_at: iso8601(meta.finished_at),
        size_kind: size.as_str(),
        attrs: match index.attrs() {
            Attrs::Basic => "basic",
            Attrs::Full => "full",
        },
        thread_count: meta.thread_count,
        fs_type: root_volume(index, &volumes, root_path).map(|v| v.fs_type.clone()),
        device_confined: options.one_file_system,
        total_allocated_bytes: root.allocated,
        total_apparent_bytes: root.apparent,
        file_count: root.file_count,
        dir_count: root.dir_count,
        error_count: meta.error_count,
        vanished_count: meta.vanished_count,
        incremental: meta.incremental,
        parent_scan_id: meta.parent_scan_id.clone(),
        // What a rescan read, and why it read the whole tree, belong to
        // its own output: the index keeps neither.
        rescanned_dirs: None,
        volatile_count: None,
        fallback_reason: None,
        volumes: volumes
            .iter()
            .zip(&kept)
            .filter(|&(_, &kept)| kept)
            .map(|(v, _)| volume_entry(v))
            .collect(),
        excluded_count: meta.excluded_count,
        excluded: excluded
            .into_iter()
            .map(|(path, reason)| ExcludedEntry {
                path: lossy(&path),
                reason,
            })
            .collect(),
        excluded_unlisted: (within.len() - shown) as u64,
    }
}

/// A saved scan's volume as `scan.volumes` names it.
fn volume_entry(v: &IndexVolume) -> VolumeEntry {
    VolumeEntry {
        mount_point: lossy(&v.mount_point),
        fs_type: v.fs_type.clone(),
        entered: v.entered,
        reason: v.reason.as_deref().and_then(reason_name),
        read_only: v.read_only,
        total_bytes: v.total_bytes.unwrap_or(0),
        free_bytes: v.free_bytes.unwrap_or(0),
        atime_updates: v.atime_updates.map(AtimeUpdates::as_str),
        used_bytes: v.used_bytes,
        dev: v.dev,
        options: v.options.clone(),
    }
}

/// Which of `volumes`, a saved scan's, lie within its entries `bases`, in
/// their order, as [`volume_within`] decides: every one where a base is the
/// root. `scan.volumes` names these, and the warning `mounts_excluded`
/// counts those of them the scan did not enter.
fn volumes_within(index: &Index, volumes: &[IndexVolume], bases: &[u32]) -> Vec<bool> {
    if bases.contains(&0) {
        return vec![true; volumes.len()];
    }
    let read_at: Vec<PathBuf> = bases
        .iter()
        .map(|&base| PathBuf::from(OsString::from_vec(query::abs_path(index, base))))
        .collect();
    let on: Vec<u64> = bases
        .iter()
        .filter_map(|&base| device_of(index, base))
        .collect();
    volumes
        .iter()
        .map(|v| {
            let mount = Path::new(OsStr::from_bytes(&v.mount_point));
            volume_within(mount, v.dev, v.entered, &read_at, &on)
        })
        .collect()
}

/// The device the entry `id` lies on (`dirs.dev`): a directory's own, a
/// file's directory's. `export --format gpscan` finds the volume it
/// records by it, as [`volumes_within`] does.
pub(super) fn device_of(index: &Index, id: u32) -> Option<u64> {
    let node = index.node(id);
    index.dir_dev(if node.is_dir() { id } else { node.parent })
}

/// Whether a volume mounted at `mount`, on device `dev`, lies within a read
/// at the paths `at`, which lie on the devices `on`: mounted at or under one
/// of them, or, entered, the volume one of them lies on. The device finds
/// that volume however the path reaches it: on a scan of `/`, macOS's Data
/// volume, mounted at `/System/Volumes/Data`, holds `/Users` and `/private`
/// through firmlinks, outside its mount point. A volume the scan did not
/// enter holds nothing it read, so only its mount point puts it within a
/// path. A device mounted twice and entered at both (a bind mount) is kept
/// at both mount points.
///
/// The devices are the paths' own, not those of the directories below
/// them, which would take a pass over every one: a volume reached through
/// a firmlink below the path and mounted elsewhere (the Data volume holds
/// `/usr/local`, below `/usr` on the System volume) is not within `/usr`.
/// `summary` names it all the same, by the bytes it finds on it.
fn volume_within(mount: &Path, dev: u64, entered: bool, at: &[PathBuf], on: &[u64]) -> bool {
    (entered && on.contains(&dev)) || at.iter().any(|at| mount.starts_with(at))
}

/// `excluded_truncated`, when `block`'s `excluded` leaves directories out:
/// how many, and the `summary` that names every one, of the saved scan
/// where it has an id. `path` is the path read, `None` for several (the
/// items of `clean`).
pub fn excluded_truncated(block: &ScanBlock, path: Option<&str>) -> Option<Warning> {
    let unlisted = block.excluded_unlisted;
    if unlisted == 0 {
        return None;
    }
    let listed = block.excluded.len();
    let hint = match (&block.id, path) {
        (Some(id), Some(path)) => {
            format!(
                "Run duscope summary --scan {id} {} --json to list every one",
                shell_quote(path)
            )
        }
        (Some(id), None) => {
            format!("Run duscope summary --scan {id} --json on each path to list every one")
        }
        (None, Some(path)) => format!(
            "Run duscope summary {} --json with the same excludes to list every one",
            shell_quote(path)
        ),
        (None, None) => {
            "Run duscope summary --json on each path with the same excludes to list every one"
                .to_owned()
        }
    };
    Some(Warning {
        code: "excluded_truncated",
        message: format!(
            "scan.excluded names the first {listed} of the {} directories the excludes kept \
             the scan out of under the path, and leaves {unlisted} out",
            listed as u64 + unlisted
        ),
        count: Some(unlisted),
        hint: Some(hint),
    })
}

/// Names `id` in `envelope`, the rows of the scan run for the verb,
/// `fresh`, that it saves once they are out, in the index directory `dir`
/// (`scan --save`, `import`, `rescan`): `scan.id`; the hint of
/// `excluded_truncated`, which names the scan to read; and the hints that
/// name the command that takes the scan again ([`scan::Retake`]), which
/// name the scan saved.
pub fn saved_as<T>(envelope: &mut Envelope<T>, fresh: &Source, id: &ScanId, dir: &Path) {
    envelope.scan.id = Some(id.to_string());
    let renewed = excluded_truncated(&envelope.scan, Some(&envelope.query.path));
    let retaken = match fresh {
        Source::Fresh { scanned, .. } => {
            scan::warnings_saved(scanned, Some((id.as_str(), &index_path(dir, id))))
        }
        Source::Saved { .. } => Vec::new(),
    };
    for warning in &mut envelope.warnings {
        if warning.code == "excluded_truncated"
            && let Some(renewed) = &renewed
        {
            warning.clone_from(renewed);
        }
        if matches!(warning.code, "partial_read" | "full_disk_access_missing")
            && let Some(renewed) = retaken.iter().find(|r| r.code == warning.code)
        {
            warning.hint.clone_from(&renewed.hint);
        }
    }
}

/// The volume the saved scan's root, at `root`, lies on, of its `volumes`
/// ([`scan::holds_root`]): `None` where the scan recorded none for it.
fn root_volume<'a>(
    index: &Index,
    volumes: &'a [IndexVolume],
    root: &Path,
) -> Option<&'a IndexVolume> {
    let dev = index.dir_dev(0)?;
    volumes.iter().find(|v| {
        scan::holds_root(
            v.dev,
            Path::new(OsStr::from_bytes(&v.mount_point)),
            dev,
            root,
        )
    })
}

/// A volume's skip reason as the envelope spells it.
fn reason_name(reason: &str) -> Option<&'static str> {
    use duscope_walk::Skip;
    [
        Skip::Firmlinked,
        Skip::Kernel,
        Skip::Network,
        Skip::OneFileSystem,
        Skip::BindCycle,
        Skip::Excluded,
        Skip::ExcludedCache,
        Skip::Containers,
    ]
    .into_iter()
    .map(Skip::as_str)
    .find(|name| *name == reason)
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A saved scan's root as it was given, `given`, as its scan block shows it:
/// as typed from a shell. In an MCP tool call ([`super::mcp::bound_roots`])
/// a spelling is shown only where the server would serve it as a path a
/// client sent and read the scan's `root` by it
/// ([`Roots::binds_to`](duscope_mcp::roots::Roots::binds_to)): absolute and
/// free of `..`, walked from `/` one part at a time, each link read where
/// it lies and its target walked in its place, every part under a root,
/// above one or on the way to one as given, and ending at `root`. Any other
/// is shown as the scan's `root`: every relative spelling and every one
/// with `..`; one through a directory the walk refuses (a link elsewhere
/// that leads to the root, or a link out of the roots and back in), which
/// names a place the roots hide; and one that no longer leads to `root`,
/// such as one through a link removed since, whose parts from there the
/// walk takes by name, and which would name the entries of the directory
/// the link led to. With `/` among the roots nothing lies outside them, and
/// every spelling is shown, as a statement then reads it in `scan_meta`.
fn as_given(given: &[u8], root: &Path) -> String {
    let Some(roots) = super::mcp::bound_roots() else {
        return lossy(given);
    };
    let path = Path::new(OsStr::from_bytes(given));
    if !roots.anything_outside() || roots.binds_to(path, root) {
        lossy(given)
    } else {
        root.to_string_lossy().into_owned()
    }
}

/// The saved scan `text` names, read as a selector: `argument` names where
/// `text` came from, as the command line spells it (`--scan`, `<OLD>`), and
/// `tool_argument` as an MCP tool call does (`scan_id`, `old`), in the
/// error of one that is no selector.
pub(super) fn selector(
    text: &str,
    argument: &str,
    tool_argument: &str,
) -> Result<ScanSelector, Failure> {
    ScanSelector::parse(text).map_err(resolve_failure(argument, tool_argument))
}

/// The failure of an engine error met reading or resolving the selector
/// `argument` (or under an MCP tool call `tool_argument`) gave, as
/// [`selector`] names them: one that is no selector, or that more than one
/// saved scan answers ([`CoreError::Selector`]), names the argument.
pub(super) fn resolve_failure<'a>(
    argument: &'a str,
    tool_argument: &'a str,
) -> impl Fn(CoreError) -> Failure + 'a {
    move |error| match error {
        CoreError::Selector(why) => {
            let named = if super::mcp::running_call().is_some() {
                tool_argument
            } else {
                argument
            };
            core_failure(CoreError::Selector(format!("{named} {why}")))
        }
        other => core_failure(other),
    }
}

/// `failure`, of a verb given `walk` and `index_args`, and a `--cursor`
/// where `paged`. A scan named outright, by `--scan` or by the cursor, is
/// read whatever attributes it holds, so [`WITH_FULL_ATTRS`] alone would
/// fail the same way again: the hint says what to give in its place. `--scan
/// latest` is the command's own choice, and keeps the hint. A tool call, which
/// takes no flags, always names the scan its verb reads: its hint names the
/// tools.
pub(super) fn attrs_of_named(
    failure: Failure,
    walk: &WalkArgs,
    index_args: &IndexArgs,
    paged: bool,
) -> Failure {
    if failure.hint.as_deref() != Some(WITH_FULL_ATTRS) {
        return failure;
    }
    if super::mcp::running_call().is_some() {
        return failure.hint(format!(
            "Call duscope_scan with attrs full, then {} again with that scan's id as scan_id",
            super::run_again()
        ));
    }
    let scan = index_args
        .scan
        .as_deref()
        .is_some_and(|text| !matches!(ScanSelector::parse(text), Ok(ScanSelector::Latest)));
    // A cursor pages its own scan alone, so no other scan stands in for it.
    let (named, other) = match (scan, paged) {
        (false, false) => return failure,
        (true, false) => (
            "--scan",
            ", or with --scan naming a scan taken with --attrs full",
        ),
        (false, true) => ("--cursor", ""),
        (true, true) => ("--scan and --cursor", ""),
    };
    // A scan named by its id or file is read at its root without a path.
    let path = if walk.path.is_none() {
        "the scan's path and "
    } else {
        ""
    };
    failure.hint(format!(
        "Rerun the command with {path}--attrs full in place of {named}{other}"
    ))
}

/// The failure an engine error is.
pub fn core_failure(error: CoreError) -> Failure {
    match error {
        CoreError::AttrsNotCollected(_) => {
            Failure::new(Exit::Runtime, "attrs_not_collected", error.to_string())
                .hint(WITH_FULL_ATTRS)
        }
        CoreError::IndexCorrupt { budget_cut, .. } => {
            // A file that claims pages it does not hold is sparse or
            // planted: no rerun reads it. A filesystem that has not yet
            // counted a file saved a moment ago is the second, rarer case.
            let hint = if budget_cut {
                "Remove the file, which claims pages it does not hold as a sparse or planted \
                 file does, and run duscope scan --save to measure the tree again; if it was \
                 saved seconds ago, rerun the command once the filesystem has counted its blocks"
            } else {
                "Run duscope scan --save to measure the tree again"
            };
            Failure::new(Exit::Index, "index_corrupt", error.to_string()).hint(hint)
        }
        CoreError::IndexUnreadable { .. } => unreadable(&error),
        CoreError::IndexVersion { .. } => {
            Failure::new(Exit::Index, "index_version_mismatch", error.to_string())
                .hint("Run duscope scan --save to write the index this duscope reads")
        }
        CoreError::ScanNotFound(_) => {
            Failure::new(Exit::NotFound, "scan_not_found", error.to_string())
                .hint("Run duscope scans to list the saved scans")
        }
        CoreError::Selector(_) => Failure::new(Exit::Usage, "usage", error.to_string())
            .hint("Run duscope scans to list the saved scans"),
        CoreError::InvalidCursor(_) => {
            Failure::new(Exit::Usage, "invalid_cursor", error.to_string())
                .hint("Rerun the command without --cursor for the first page")
        }
        CoreError::SqlDenied(_) => Failure::new(Exit::Runtime, "sql_denied", error.to_string())
            .hint("Rerun duscope query with one SELECT of the tables duscope schema lists"),
        CoreError::SqlTimeout(TimedOut::Ran(_)) => {
            Failure::new(Exit::Runtime, "sql_timeout", error.to_string())
                .hint("Rerun duscope query with a narrower statement, or a --timeout up to 60")
        }
        // It waited for another statement, which no --timeout of its own
        // shortens.
        CoreError::SqlTimeout(TimedOut::Behind(_)) => {
            Failure::new(Exit::Runtime, "sql_timeout", error.to_string())
                .hint("Run the statement again once the earlier one has ended")
        }
        CoreError::SqlInvalid(_) => Failure::new(Exit::Usage, "usage", error.to_string())
            .hint("Run duscope schema to list the tables and their columns"),
        CoreError::HandleInvalid(_) => {
            Failure::new(Exit::Runtime, "handle_invalid", error.to_string())
                .hint("Run duscope explain --json again for a fresh handle")
        }
        CoreError::HandleExpired => {
            Failure::new(Exit::Runtime, "handle_expired", error.to_string())
                .hint("Run duscope explain --json again for a fresh handle")
        }
        // A handle signs what the saved scan saw: a new one needs a scan of
        // what is there now first.
        CoreError::PathChanged(_) => Failure::new(Exit::Runtime, "path_changed", error.to_string())
            .hint(if super::mcp::running_call().is_some() {
                // Under a tool call: the tools, which take no flags.
                "Call duscope_scan for the tree that holds it, then duscope_explain again for a \
                 handle of what is there now"
            } else {
                "Rescan the tree that holds it (duscope rescan), then run duscope explain --json \
                 again for a handle of what is there now"
            }),
        CoreError::PlanStopped => Failure::new(Exit::Interrupted, "interrupted", error.to_string()),
        // A directory a tool call's plan could not hold open: refused as
        // the system refused it, never as replaced.
        CoreError::PlanHold { ref source, .. }
            if source.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            Failure::new(Exit::Permission, "permission_denied", error.to_string())
                .hint(denied_hint("a directory"))
        }
        CoreError::CleanOverlap(_) => Failure::new(Exit::Usage, "usage", error.to_string())
            .hint("Rerun duscope clean naming each item once, and none inside another"),
        // Past a limit of a gzipped file or a pipe, which a regular file not
        // gzipped is not held to: whether to import the tree that way is
        // the person's to choose, a small file then taking memory by the
        // tree it describes, not by its own size.
        CoreError::ImportInvalid(ref why) if import::past_limits(why) => {
            Failure::new(Exit::Usage, "usage", error.to_string())
                .hint(
                    "Rerun duscope import on the export saved to a file, not gzipped, if you \
                     trust it",
                )
                .for_the_user()
        }
        CoreError::ImportInvalid(_) => Failure::new(Exit::Usage, "usage", error.to_string())
            .hint("Rerun duscope import with --format naming the tool that wrote the file"),
        CoreError::UntrustedIndex(ref file) => {
            let hint = format!(
                "Rerun the command with --trust {} if you trust the file",
                shell_quote(file)
            );
            Failure::new(Exit::Runtime, "untrusted_index", error.to_string()).hint(hint)
        }
        // The saved scans a linked `scans` leads to are outside the index
        // directory, as a file --trust does not name is: the same code, and
        // the user, not an agent, moves the folder.
        CoreError::LinkedScans(_) => {
            Failure::new(Exit::Runtime, "untrusted_index", error.to_string())
                .hint(duscope_core::index::LINKED_SCANS_HINT)
        }
        CoreError::PathUnreadable {
            ref path,
            ref source,
        } => path_failure(path, source),
        // What a scan, an import or a rescan builds holds more than the
        // arena's fields: the same tree overflows them again.
        CoreError::ArenaFull(_) => Failure::new(Exit::Runtime, "io_error", error.to_string())
            .hint("Run duscope scan on one folder of the tree at a time")
            .not_retryable(),
        CoreError::HandleKey {
            ref file,
            malformed,
            ..
        } => handle_key_failure(&error, file, malformed),
        // Raised in a tool call alone: a directory that could not be listed,
        // or the call's share of the descriptor limit held.
        CoreError::PlanHold { .. } => Failure::new(Exit::Runtime, "io_error", error.to_string())
            .hint("Call duscope_delete again with fewer items, or once the directory can be read"),
        CoreError::ExportWrite(_) => Failure::new(Exit::Runtime, "io_error", error.to_string())
            .hint("Run duscope export again once the output can be written"),
        CoreError::ImportRead(_) => Failure::new(Exit::Runtime, "io_error", error.to_string())
            .hint("Run duscope import again once the file can be read"),
        CoreError::IndexWrite { .. } => {
            Failure::new(Exit::Runtime, "index_write_failed", error.to_string())
                .hint("Run the command again with --index-dir naming a writable directory")
        }
        CoreError::IndexWriteStopped => {
            Failure::new(Exit::Interrupted, "interrupted", error.to_string())
        }
        CoreError::Config { .. } | CoreError::ConfigRead { .. } => crate::config_failure(&error),
        // A rule table its verb reads, which names its file and line.
        rules @ CoreError::Rules { .. } => Failure::new(Exit::Usage, "usage", rules.to_string())
            .hint("Fix the table the message names, or run the command without it"),
    }
}

/// The failure of `error`, the handle key `file` that could not be read
/// or made; `malformed` where it is there but no key this user alone
/// holds, which a rerun finds as it is.
fn handle_key_failure(error: &CoreError, file: &str, malformed: bool) -> Failure {
    let explain = if super::mcp::running_call().is_some() {
        "call duscope_explain again"
    } else {
        "run duscope explain --json again"
    };
    let failure = Failure::new(Exit::Runtime, "io_error", error.to_string());
    if malformed {
        failure
            .hint(format!(
                "Remove {}, which duscope makes again, then {explain} for a fresh handle",
                shell_quote(file)
            ))
            .not_retryable()
    } else {
        failure.hint(format!(
            "Check that {} can be read and its folder written, then {explain}",
            shell_quote(file)
        ))
    }
}

/// The failure of `error`, a saved scan, or the directory of saved scans,
/// that the system did not let duscope read ([`CoreError::IndexUnreadable`]),
/// not what the file holds: `permission_denied` where its permissions
/// refused it, which the user can change, with the `chmod` for it; else
/// `io_error`, which a later run may not meet (the descriptor limit, a
/// failing disk, a server gone).
fn unreadable(error: &CoreError) -> Failure {
    match error {
        CoreError::IndexUnreadable {
            kind: std::io::ErrorKind::PermissionDenied,
            file,
            ..
        } => {
            let access = if Path::new(file).is_dir() {
                "u+rwx"
            } else {
                "u+r"
            };
            let hint = chmod_hint(
                Path::new(file),
                access,
                "or rerun duscope as a user who can read it",
            );
            Failure::new(Exit::Permission, "permission_denied", error.to_string()).hint(hint)
        }
        _ => Failure::new(Exit::Runtime, "io_error", error.to_string()).hint(
            "Rerun the command once the system can read the file again (the descriptor limit \
             raised with ulimit -n, the disk or the file server back)",
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use duscope_core::{CoreError, TimedOut};
    use duscope_testkit::TestEnv;

    use super::{
        Confinement, Json, SCRATCH_TRIES, core_failure, draw, no_room, scratch_dir, unsaved_error,
        volume_within,
    };

    #[test]
    fn p5_cli_07b_a_save_leaves_the_scan_unsaved_for_want_of_room_or_leave_alone() {
        // EPERM, EACCES, ENOSPC and EROFS have one number on both systems;
        // EDQUOT has its own on each.
        let edquot = match std::env::consts::OS {
            "linux" => 122,
            "macos" => 69,
            other => panic!("no EDQUOT known for {other}"),
        };
        let unsaved = [1, 13, 28, 30, edquot];
        for errno in 1..=200 {
            assert_eq!(
                unsaved_error(errno),
                unsaved.contains(&errno),
                "{errno}: {}",
                std::io::Error::from_raw_os_error(errno)
            );
            // As a save's failure says it: the last number of the message.
            let message = format!(
                "cannot write the index /i/scans/3f9a.db: {} (os error {errno})",
                std::io::Error::from_raw_os_error(errno).kind()
            );
            assert_eq!(no_room(&message), unsaved.contains(&errno), "{message}");
        }
        // SQLite's own word for a full volume, which carries no number.
        assert!(no_room(
            "cannot write the index /i/scans/3f9a.db: database or disk is full"
        ));
        for other in [
            "cannot write the index /i/scans/3f9a.db: disk I/O error",
            "cannot write the index /i/scans/3f9a.db: File exists (os error 17)",
            "cannot write the index /i/scans/3f9a.db: (os error 13) then (os error 17)",
            "cannot write the index /i/scans/3f9a.db: (os error 13",
            "cannot write the index /i/scans/3f9a.db: (os error x)",
        ] {
            assert!(!no_room(other), "{other}");
        }
    }

    #[test]
    fn p5_cli_09_a_scratch_directory_has_a_name_no_one_can_make_first() {
        let env = TestEnv::new();
        let temp = env.tmp_dir();
        // The digits come from the random source: two names differ.
        let first = scratch_dir(&temp, "top", draw).unwrap();
        let second = scratch_dir(&temp, "top", draw).unwrap();
        for dir in [&first, &second] {
            let name = dir.file_name().unwrap().to_str().unwrap();
            let digits = name.strip_prefix("duscope-top-").unwrap();
            assert_eq!(digits.len(), 16, "{name}");
            assert!(digits.bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
            let mode = std::fs::metadata(dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{name}");
        }
        assert_ne!(first, second);
        std::fs::remove_dir(&first).unwrap();
        std::fs::remove_dir(&second).unwrap();
        // A name made first is drawn again, past it.
        let taken = temp.join(format!("duscope-export-{:016x}", 7));
        std::fs::create_dir(&taken).unwrap();
        let mut draws = [7_u64, 7, 9].into_iter();
        let dir = scratch_dir(&temp, "export", || Ok(draws.next().unwrap())).unwrap();
        assert_eq!(dir, temp.join(format!("duscope-export-{:016x}", 9)));
        // Every name taken: io_error, with the hint, after a few draws.
        let mut draws = 0;
        let failure = scratch_dir(&temp, "export", || {
            draws += 1;
            Ok(7)
        })
        .unwrap_err();
        assert_eq!(failure.code, "io_error");
        assert_eq!(draws, SCRATCH_TRIES + 1);
        assert!(failure.hint.unwrap().contains("--index-dir"));
    }

    #[test]
    fn p5_cli_09_saved_options_read_as_the_file_spells_them() {
        // serde_json's private token, as the first key: a `Value` would read
        // the string as the options.
        let token = r#"{"$serde_json::private::RawValue":"{\"one_file_system\":true}"}"#;
        let plain: Json = serde_json::from_str(r#"{"one_file_system":true}"#).unwrap();
        let spelled: Json = serde_json::from_str(token).unwrap();
        assert_ne!(spelled, plain);
        let Json::Object(map) = &spelled else {
            panic!("{spelled:?}")
        };
        assert_eq!(
            map.keys().collect::<Vec<_>>(),
            ["$serde_json::private::RawValue"]
        );
        let confined: Confinement = serde_json::from_str(token).unwrap_or_default();
        assert!(!confined.one_file_system);
        let confined: Confinement = serde_json::from_str(r#"{"one_file_system":true}"#).unwrap();
        assert!(confined.one_file_system);
        // Equal options compare equal, numbers as numbers.
        let a: Json = serde_json::from_str(r#"{"depth":3,"x":[1.5,null,"s",false]}"#).unwrap();
        let b: Json = serde_json::from_str(r#"{"x":[1.5,null,"s",false],"depth":3}"#).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn p5_core_14_a_statement_that_never_ran_is_offered_no_timeout() {
        let behind = core_failure(CoreError::SqlTimeout(TimedOut::Behind(5)));
        assert_eq!(behind.code, "sql_timeout");
        assert!(
            behind.message.starts_with("the statement did not run: "),
            "{}",
            behind.message
        );
        assert_eq!(
            behind.hint.as_deref(),
            Some("Run the statement again once the earlier one has ended")
        );
        let ran = core_failure(CoreError::SqlTimeout(TimedOut::Ran(5)));
        assert_eq!(ran.code, "sql_timeout");
        assert_eq!(ran.message, "the statement ran past the 5 s --timeout");
        assert!(ran.hint.unwrap().contains("--timeout"));
    }

    /// A volume: its mount point, its device, and whether the scan entered
    /// it.
    type Volume<'m> = (&'m str, u64, bool);

    /// The mount points of `volumes` within a read at `at`, a path on device
    /// `on`.
    fn within<'m>(volumes: &[Volume<'m>], at: &str, on: u64) -> Vec<&'m str> {
        let at = [PathBuf::from(at)];
        volumes
            .iter()
            .filter(|&&(mount, dev, entered)| {
                volume_within(Path::new(mount), dev, entered, &at, &[on])
            })
            .map(|&(mount, _, _)| mount)
            .collect()
    }

    #[test]
    fn p5_sec_07_a_directory_a_plan_cannot_hold_fails_as_the_system_refused_it() {
        use duscope_core::CoreError;

        use super::core_failure;
        use crate::verbs::Exit;

        let held = |kind: std::io::ErrorKind| {
            core_failure(CoreError::PlanHold {
                path: "/r/dir".to_owned(),
                source: std::io::Error::from(kind),
            })
        };
        let denied = held(std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            (denied.exit, denied.code),
            (Exit::Permission, "permission_denied")
        );
        assert!(denied.message.contains("/r/dir"), "{}", denied.message);
        let other = held(std::io::ErrorKind::Other);
        assert_eq!((other.exit, other.code), (Exit::Runtime, "io_error"));
        assert!(!other.message.contains("replaced"), "{}", other.message);
    }

    #[test]
    fn p5_cli_02_a_path_keeps_the_volume_it_lies_on_and_those_under_it() {
        // Linux: the root's volume is mounted above the root.
        let linux = [
            ("/", 1, true),
            ("/home", 2, true),
            ("/home/u/img", 3, true),
            ("/srv", 4, true),
        ];
        assert_eq!(within(&linux, "/home/u", 2), ["/home", "/home/u/img"]);
        assert_eq!(within(&linux, "/home/u/img", 3), ["/home/u/img"]);
        assert_eq!(within(&linux, "/home/u/img/a", 3), ["/home/u/img"]);
        assert_eq!(within(&linux, "/var/x", 1), ["/"]);
        // A mount point named by its prefix's sibling is not under it.
        let sibling = [("/", 1, true), ("/home2", 2, true)];
        assert_eq!(within(&sibling, "/home", 1), ["/"]);
        // macOS, a scan below `/`: the root's volume is the Data volume,
        // whose mount point is not on the path to anything it holds through
        // a firmlink.
        let data = [
            ("/System/Volumes/Data", 1, true),
            ("/private/tmp/x/img", 2, true),
        ];
        assert_eq!(
            within(&data, "/private/tmp/x/sub", 1),
            ["/System/Volumes/Data"]
        );
        assert_eq!(
            within(&data, "/private/tmp/x", 1),
            ["/System/Volumes/Data", "/private/tmp/x/img"]
        );
        assert_eq!(
            within(&data, "/private/tmp/x/img/d", 2),
            ["/private/tmp/x/img"]
        );
    }

    #[test]
    fn p5_cli_02_a_scan_of_slash_keeps_the_data_volume_below_a_firmlink() {
        // macOS, a scan of `/`: the root's volume is the read-only System
        // volume (device 1); the Data volume (device 2), mounted at
        // /System/Volumes/Data, holds /private and /Users through firmlinks.
        let slash = [("/", 1, true), ("/System/Volumes/Data", 2, true)];
        assert_eq!(
            within(&slash, "/private/tmp/x", 2),
            ["/System/Volumes/Data"]
        );
        assert_eq!(within(&slash, "/Users/u", 2), ["/System/Volumes/Data"]);
        assert_eq!(within(&slash, "/bin", 1), ["/"]);
        assert_eq!(within(&slash, "/", 1), ["/", "/System/Volumes/Data"]);
        // /usr lies on the System volume; the Data volume it holds at
        // /usr/local, through a firmlink, is not looked for.
        assert_eq!(within(&slash, "/usr", 1), ["/"]);
    }

    #[test]
    fn p5_cli_02_a_device_mounted_twice_is_kept_where_entered() {
        // A bind mount: /home's device again at /srv/home, entered at both.
        let bound = [("/", 1, true), ("/home", 2, true), ("/srv/home", 2, true)];
        assert_eq!(within(&bound, "/home/u", 2), ["/home", "/srv/home"]);
        assert_eq!(within(&bound, "/srv/home/u", 2), ["/home", "/srv/home"]);
        assert_eq!(within(&bound, "/srv/www", 1), ["/"]);
        // A bind mount of the root's device the walk did not enter (a cycle,
        // or -x) holds nothing a read beside it lies on.
        let cycle = [("/", 1, true), ("/home/u/loop", 1, false)];
        assert_eq!(within(&cycle, "/var", 1), ["/"]);
        assert_eq!(within(&cycle, "/home/u", 1), ["/", "/home/u/loop"]);
    }

    /// Where the file claims pages it does not hold (the error's typed
    /// fact, never its words), the hint names a sparse or planted file
    /// first and a rerun second; for any other damage, and for the ceiling
    /// no scan comes near, it says to scan again, whatever the message
    /// says: a message holds the file's path and text of the file's.
    #[test]
    fn p5_sec_11_a_budget_cut_by_the_blocks_on_disk_hints_a_planted_file() {
        let hint = |message: &str, budget_cut: bool| {
            super::core_failure(duscope_core::CoreError::IndexCorrupt {
                file: "s.db".to_owned(),
                message: message.to_owned(),
                budget_cut,
            })
            .hint
            .unwrap()
        };
        let cut = "a read ran past 1048576 steps, more than a file holding 8 pages needs: it \
                   claims 909 pages, but its blocks on disk and the data it holds give 8";
        let planted = hint(cut, true);
        assert!(
            planted.starts_with("Remove the file, which claims pages"),
            "{planted}"
        );
        assert!(
            planted.contains("rerun the command once the filesystem"),
            "{planted}"
        );
        let scan = "Run duscope scan --save to measure the tree again";
        assert_eq!(hint(cut, false), scan);
        assert_eq!(hint("database disk image is malformed", false), scan);
        let ceiling =
            "a read ran past 34359738368 steps, the most a read may take, whatever the file";
        assert_eq!(hint(ceiling, false), scan);
    }
}
