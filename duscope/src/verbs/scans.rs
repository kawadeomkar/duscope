//! `scans`: the saved scans under the index directory, listed newest
//! first (with PATHs, those of the directories named and of directories
//! under them); with `--prune`, the ones past keeping removed, and the
//! temporary and spill files left behind; with `--check`, one checked for
//! damage and for changes to its tree.
//!
//! The listing and `--prune` read each saved scan and close it before they
//! open the next, so that they read every one however many there are. A
//! file they leave out is a `partial_read` warning in the envelope: those
//! of an older index version, counted, and those that cannot be read, with
//! the first one's reason.
//!
//! `--prune` keeps the five newest scans of each root and every scan under
//! seven days old, a temporary file (`<id>.db.tmp-<pid>`) while its writer
//! runs and for 24 hours, and a spill file for seven days. A scan of an
//! older index version, which an earlier release saved and no lookup reads,
//! goes whatever its age; `scans` counts them, with the hint to scan again.
//! Any other file it cannot read as an index is left alone, one of a newer
//! index version too, and so is anything in `scans` that is
//! not a regular file named as the index writer names its temporary files,
//! and anything in `out` that is not a regular file with a spill's name; a
//! `scans` or `out` that is a symbolic link is refused before anything is
//! removed, and each file is removed through the folder opened once, while
//! it is still the file listed. A file gone since it was listed is passed
//! over, and one that cannot be removed stops nothing: the rest go, the
//! listing says what went, and the failure, on stderr, what stayed.
//!
//! `--check` runs `PRAGMA quick_check`, a damaged file exiting 5
//! (`index_corrupt`), then sweeps every directory the scan holds
//! (`duscope_core::check`): one that changed since makes the scan
//! `structurally_stale`, exiting 1 (`index_stale`) with the row printed.
//! The index directory, which the save itself wrote to, is left out of the
//! sweep with everything under it, by its own path and, where the scan's
//! root is another path to it or to a directory above it, by the root's;
//! never the scan's root. A root above the point where another path joins
//! (`/System/Volumes/Data` itself, a directory above a bind mount) reaches
//! it by a path not left out, and its saves make the scan stale.
//!
//! What an MCP server's tools leave in the index directory is bounded by the
//! server itself, as it starts and after each call ([`trim_served`]): its
//! spill files (named `mcp-` before the verb) to the newest 16 and 64 MiB,
//! and the scans its tools saved, each marked so by an empty file named for
//! its id in the index directory's `mcp` ([`mark_served`]), to the newest 8.
//! A scan without a mark, as every scan saved from a shell is, and a spill
//! without the `mcp-`, are a person's, and the server never removes them.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use duscope_core::CoreError;
use duscope_core::check;
use duscope_core::envelope::{
    CheckedEntry, Listing, ListingQuery, PrunedEntry, SCHEMA_VERSION, SavedScanEntry, Tool, Warning,
};
use duscope_core::index::{Index, ScanId, ScanMeta, older_major};
use duscope_core::query::{
    Node, ScanQuery, TreeView, clock, index_files, resolve_scan, shortest_prefix, timegrammar,
};
use duscope_mcp::roots::Visibility;
use duscope_walk::{Attrs, CheckedDir, RemoveError};

use super::next::{self, Hints};
use super::source::{core_failure, older_skipped, scanned};
use super::{Exit, Failure};
use crate::cli::ScansArgs;
use crate::out::{Output, is_served_spill_name, is_spill_name, iso8601, open_own, thousands};

/// Scans of one root `--prune` keeps whatever their age.
const KEEP_NEWEST: usize = 5;

/// How long `--prune` keeps every scan, and a spill file.
const KEEP_DAYS: u64 = 7;

/// How long `--prune` keeps the files of a write whose writer's process id
/// still runs, when no process holds the lock of its lock file: one of an
/// earlier duscope, which made none, one on a filesystem that takes no
/// locks, or one whose id another process has since.
const TEMP_HOURS: u64 = 24;

const DAY_NS: i64 = 86_400 * 1_000_000_000;

/// The spill files of MCP tools' verbs a server keeps, the newest: past
/// this many, or past [`SERVED_SPILL_BYTES`] together, the oldest go, and
/// the newest always stays. `query`'s spill holds 16 MiB of answer at most;
/// another verb's is bounded by what it lists, the paths of a tree whose
/// depth nothing caps, so one spill alone can pass the bytes.
const SERVED_SPILLS: usize = 16;

/// The bytes of the spill files of MCP tools' verbs a server keeps.
const SERVED_SPILL_BYTES: u64 = 64 << 20;

/// The scans MCP tools saved that a server keeps, the newest.
const SERVED_SCANS: usize = 8;

/// The index directory's folder of marks, an empty file named for the id of
/// each scan an MCP tool saved ([`mark_served`]).
const SERVED_MARKS: &str = "mcp";

/// What the folder of marks holds, as a failure names it.
const MARKS: &str = "marks of the scans MCP tools saved";

/// `scans`, `scans --prune` or `scans --check`.
pub fn run(args: &ScansArgs, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    let listed = if args.prune {
        output.fields_first::<PrunedEntry>("scans --prune")?
    } else if args.check.is_some() {
        output.fields_first::<CheckedEntry>("scans --check")?
    } else {
        output.fields_first::<SavedScanEntry>("scans")?
    };
    if listed {
        return Ok(());
    }
    let dir = match index_dir {
        Some(dir) => dir.to_owned(),
        None => {
            duscope_core::index::default_dir(|name| std::env::var_os(name)).ok_or_else(|| {
                Failure::new(
                    Exit::Usage,
                    "usage",
                    "no index directory: neither HOME nor XDG_CACHE_HOME is set",
                )
                .hint("Run duscope scans with --index-dir naming the directory")
            })?
        }
    };
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    let now = match &args.test_now {
        Some(text) => timegrammar::parse_date(text)
            .map(|date| date.ns)
            .map_err(|e| Failure::new(Exit::Usage, "usage", format!("--test-now {e}")))?,
        None => clock::now(),
    };
    if args.prune {
        prune(&dir, now, output)
    } else if let Some(selector) = &args.check {
        check(&dir, selector, &args.trust, now, output)
    } else {
        list(&dir, &args.paths, output)
    }
}

/// A saved scan as `scans` read it, its file closed since: what a row of
/// the listing shows, and what `--prune` ranks it by.
struct Saved {
    meta: ScanMeta,
    root: PathBuf,
    file: PathBuf,
    version: String,
    attrs: Attrs,
    entry_count: u64,
    /// The root's row: the scan's totals.
    totals: Node,
    /// Whether the roots of the MCP tool call it is read for keep it from
    /// the client: a scan that followed symbolic links, which may hold
    /// trees outside them.
    hidden: bool,
}

/// What [`saved`] read of the saved scans.
#[derive(Default)]
struct Read {
    /// The scans read, newest first.
    scans: Vec<Saved>,
    /// The files of an older index version ([`older_major`]), which no
    /// lookup reads.
    older: Vec<(ScanId, PathBuf)>,
    /// The other files that could not be read, each with why.
    unread: Vec<(ScanId, String)>,
}

/// The saved scans among `files`, each opened, read and closed before the
/// next is opened, so that however many there are, one is open at a time:
/// one file's descriptors, and one connection's pages under the process's
/// heap limit for `SQLite`. A file that cannot be read gets a line on
/// stderr, with why, but one of an older index version, which the listing
/// counts in one warning and `--prune` removes.
fn saved(files: &[(ScanId, PathBuf)]) -> Read {
    let roots = super::mcp::bound_roots();
    let mut read = Read::default();
    for (id, file) in files {
        match Index::open(file) {
            Ok(index) => {
                // The root's row gives the listing its totals; a file whose
                // rows cannot be read is left to --check.
                let totals = index.node(0);
                if let Some(e) = index.failure() {
                    let why = format!("cannot read the index {}: {e}", file.display());
                    log::warn!("{why}");
                    read.unread.push((id.clone(), why));
                    continue;
                }
                read.scans.push(Saved {
                    hidden: roots
                        .as_ref()
                        .is_some_and(|roots| roots.scan_visibility(&index) == Visibility::Hidden),
                    meta: index.meta().clone(),
                    root: index.root_path().to_owned(),
                    file: index.file().to_owned(),
                    version: index.version().to_owned(),
                    attrs: index.attrs(),
                    entry_count: u64::from(index.len()),
                    totals,
                });
            }
            Err(CoreError::IndexVersion { found, .. }) if older_major(&found) => {
                log::debug!("{} is of the older index version {found}", file.display());
                read.older.push((id.clone(), file.clone()));
            }
            // Gone since the folder was listed: another prune, or an MCP
            // server's trim, removed it, and there is nothing to leave out.
            Err(_) if gone(file) => {
                log::debug!("{} has gone since it was listed", file.display());
            }
            Err(e) => {
                log::warn!("{e}");
                read.unread.push((id.clone(), e.to_string()));
            }
        }
    }
    read.scans.sort_by(|a, b| {
        (b.meta.started_at, &b.meta.scan_id).cmp(&(a.meta.started_at, &a.meta.scan_id))
    });
    read
}

/// Whether no file is at `path` now: its lstat ([`Found::at`]) finds
/// nothing there.
fn gone(path: &Path) -> bool {
    Found::at(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The warning of a listing that leaves out `count` saved scans of an
/// older index version in the index directory `dir`; none when it leaves
/// none out.
fn older_left_out(dir: &Path, count: usize) -> Option<Warning> {
    let (scans, are, them) = if count == 1 {
        ("scan", "is", "it")
    } else {
        ("scans", "are", "them")
    };
    (count > 0).then(|| Warning {
        code: "partial_read",
        message: format!(
            "{} saved {scans} in {} {are} of an older index version, which this duscope cannot \
             read, so the listing and its total leave {them} out",
            thousands(count as u64),
            dir.display()
        ),
        count: Some(count as u64),
        hint: Some(format!("Run duscope scans --prune to remove {them}")),
    })
}

/// The warning of a listing, or of `--prune` (`pruning`), that leaves out
/// the files `unread` of the index directory `dir`, named as saved scans,
/// which could not be read: how many, and why the first could not; none
/// when there are none.
fn unread_left_out(dir: &Path, unread: &[(ScanId, String)], pruning: bool) -> Option<Warning> {
    let ((id, why), count) = (unread.first()?, unread.len());
    let fate = match (pruning, count) {
        (false, 1) => "the listing and its total leave it out",
        (false, _) => "the listing and its total leave them out",
        (true, 1) => "--prune left it alone and did not count it",
        (true, _) => "--prune left them alone and counted none of them",
    };
    let scans = dir.join("scans");
    let (message, hint) = if count == 1 {
        (
            format!(
                "1 file in {} named as a saved scan could not be read, so {fate}: {why}",
                scans.display()
            ),
            format!("Run duscope scans --check {id} to see why it cannot be read"),
        )
    } else {
        (
            format!(
                "{} files in {} named as saved scans could not be read, so {fate}; the first: \
                 {why}",
                thousands(count as u64),
                scans.display()
            ),
            format!("Run duscope scans --check {id} to see why the first cannot be read"),
        )
    };
    Some(Warning {
        code: "partial_read",
        message,
        count: Some(count as u64),
        hint: Some(hint),
    })
}

/// The listing of saved scans: every one, or with `paths`, those whose
/// root is one of them or lies under one.
fn list(dir: &Path, paths: &[PathBuf], output: &Output) -> Result<(), Failure> {
    // People see each id's shortest prefix among every index file, so the
    // prefix they type to --scan names this one.
    let files = index_files(dir).map_err(core_failure)?;
    let Read {
        mut scans,
        older,
        unread,
    } = saved(&files);
    if !paths.is_empty() {
        let cwd = std::env::current_dir().map_err(|e| {
            Failure::new(
                Exit::Runtime,
                "io_error",
                format!("cannot read the working directory: {e}"),
            )
        })?;
        let under: Vec<PathBuf> = paths
            .iter()
            .map(|p| super::source::real_path(&cwd, p))
            .collect();
        scans.retain(|scan| under.iter().any(|p| scan.root.starts_with(p)));
    }
    // An MCP tool call lists only what its roots let it read.
    scans.retain(|scan| !scan.hidden);
    let ids: Vec<&str> = files.iter().map(|(id, _)| id.as_str()).collect();
    let entries: Vec<SavedScanEntry> = scans
        .iter()
        .map(|scan| {
            let (meta, root) = (&scan.meta, &scan.totals);
            let id = meta.scan_id.to_string();
            SavedScanEntry {
                short_id: shortest_prefix(&id, &ids).to_owned(),
                id,
                root: scan.root.to_string_lossy().into_owned(),
                started_at: iso8601(meta.started_at),
                finished_at: iso8601(meta.finished_at),
                attrs: match scan.attrs {
                    Attrs::Basic => "basic",
                    Attrs::Full => "full",
                },
                entry_count: scan.entry_count,
                allocated_bytes: root.allocated,
                apparent_bytes: root.apparent,
                file_count: root.file_count,
                dir_count: root.dir_count,
                parent_scan_id: meta.parent_scan_id.clone(),
                source: meta.source.clone(),
                index_version: scan.version.clone(),
                index_bytes: fs::metadata(&scan.file).map_or(0, |m| m.len()),
                index_path: scan.file.to_string_lossy().into_owned(),
            }
        })
        .collect();
    let bytes: u64 = entries.iter().map(|e| e.index_bytes).sum();
    // Saved scans of an older index version are no rows: none can be
    // read. They are counted, with what to do.
    let n = thousands(older.len() as u64);
    let footer = format!(
        "{} saved scans · {} in {}{}",
        thousands(entries.len() as u64),
        output.units.size(bytes),
        dir.display(),
        if older.is_empty() {
            String::new()
        } else {
            format!(" · {n} of an older index version not read")
        }
    );
    // The envelope's warnings reach stderr in the formats people read
    // (`Output::listing`); JSON keeps them in the envelope, and this line
    // says it on stderr there.
    if !older.is_empty() && output.is_json() {
        let (scans, are, them) = if older.len() == 1 {
            ("scan", "is", "it")
        } else {
            ("scans", "are", "them")
        };
        log::warn!(
            "{n} saved {scans} in {} {are} of an older index version, which this duscope \
             cannot read: run duscope scan --save on a tree to scan it again, and duscope \
             scans --prune removes {them}",
            dir.display()
        );
    }
    let mut listed = listing("scans", dir, entries);
    // A file left out is a warning, never a gap in a listing that looks
    // whole.
    listed.warnings = older_left_out(dir, older.len())
        .into_iter()
        .chain(unread_left_out(dir, &unread, false))
        .collect();
    // The newest scan, at the top.
    if let Some(newest) = listed.entries.first()
        && let Some(mut hints) = Hints::new(Some(&newest.id), Some(Path::new(&newest.index_path)))
    {
        let root = Some(newest.root.as_str());
        listed.next = hints
            .run("summary", root, &[])
            .run("top", root, &[])
            .run("caches", root, &[])
            .done();
    }
    output.listing(&listed, &footer)
}

/// `--prune`. A `scans` or `out` that is a symbolic link is refused before
/// anything is removed: files are removed from the index directory's own
/// folders, each opened once and removed from through its descriptor,
/// never from one a link leads to.
fn prune(dir: &Path, now: i64, output: &Output) -> Result<(), Failure> {
    let scans = folder(
        dir,
        "scans",
        "saved scans",
        "Put the folder the link leads to in its place, then run duscope scans --prune again",
    )?;
    let out = folder(
        dir,
        "out",
        "spills",
        "Remove the link, then run duscope scans --prune again",
    )?;
    let mut pruned = Pruned::default();
    let mut kept = 0u64;
    let mut warnings = Vec::new();
    if let Some(scans) = &scans {
        // The scans of each root, newest first: the first five stay, and
        // any younger than a week. A scan dated in the future is neither:
        // it goes.
        let mut by_root: BTreeMap<Vec<u8>, Vec<Saved>> = BTreeMap::new();
        let mut future = Vec::new();
        let read = saved(&index_files(dir).map_err(core_failure)?);
        warnings.extend(unread_left_out(dir, &read.unread, true));
        for scan in read.scans {
            if scan.meta.in_the_future(now) {
                future.push(scan);
                continue;
            }
            by_root
                .entry(scan.meta.root.clone())
                .or_default()
                .push(scan);
        }
        for of_root in by_root.into_values() {
            for (n, scan) in of_root.into_iter().enumerate() {
                let age = now.saturating_sub(scan.meta.finished_at);
                let young = age < DAY_NS * i64::try_from(KEEP_DAYS).unwrap_or(i64::MAX);
                if n < KEEP_NEWEST || young {
                    kept += 1;
                    continue;
                }
                pruned.take_scan(scans, &scan.file, &scan.meta.scan_id);
            }
        }
        for scan in future {
            pruned.take_scan(scans, &scan.file, &scan.meta.scan_id);
        }
        // No lookup reads a scan of an older index version, and no rule
        // of keeping can: its root and times are not read.
        for (id, file) in read.older {
            pruned.take_scan(scans, &file, &id);
        }
        for stray in stray_temporaries(dir) {
            stray.remove(|file| pruned.take_write(scans, file));
        }
    }
    if let Some(out) = &out {
        for file in old_spills(dir) {
            pruned.take(out, &file, "spill", None);
        }
    }
    let bytes: u64 = pruned.removed.iter().map(|r| r.size_bytes).sum();
    let stayed = match pruned.failed.len() {
        0 => String::new(),
        n => format!(" · {} not removed", thousands(n as u64)),
    };
    let footer = format!(
        "removed {} files, {} · kept {} saved scans{stayed}",
        thousands(pruned.removed.len() as u64),
        output.units.size(bytes),
        thousands(kept)
    );
    let failure = pruned.failure();
    let mut listed = listing("scans --prune", dir, pruned.removed);
    listed.warnings = warnings;
    output.listing(&listed, &footer)?;
    // What was removed is listed; what could not be is the failure, on
    // stderr, the output standing.
    failure.map_or(Ok(()), Err)
}

/// What `--prune` removed, and the failures of what it could not remove.
#[derive(Default)]
struct Pruned {
    removed: Vec<PrunedEntry>,
    failed: Vec<Failure>,
}

impl Pruned {
    /// Removes `file` from `folder` ([`remove`]), a row of the listing; one
    /// gone since it was listed (another prune, or an MCP server's trim,
    /// removed it) is what was asked, and is passed over. One that cannot
    /// be removed is a failure, and the rest are still removed.
    fn take(&mut self, folder: &CheckedDir, file: &Found, kind: &'static str, id: Option<String>) {
        match remove(folder, file, kind, id) {
            Ok(row) => self.removed.push(row),
            Err(failure) => self.not_removed(folder, &file.path, failure),
        }
    }

    /// [`Pruned::take`] of a file of a write ([`Stray::remove`]): one gone
    /// or made again since it was listed is passed over ([`moved_on`]).
    /// Whether the file is gone from its name.
    fn take_write(&mut self, folder: &CheckedDir, file: &Found) -> bool {
        match remove(folder, file, "temporary", None) {
            Ok(row) => {
                self.removed.push(row);
                true
            }
            Err(failure) => moved_on(folder, file).unwrap_or_else(|| {
                self.failed.push(failure);
                false
            }),
        }
    }

    /// [`Pruned::take`] of the saved scan `id`, at `file`, whose file
    /// [`saved`] read and closed.
    fn take_scan(&mut self, folder: &CheckedDir, file: &Path, id: &ScanId) {
        match Found::at(file) {
            Ok(found) => self.take(folder, &found, "index", Some(id.to_string())),
            Err(e) => self.not_removed(folder, file, not_removed(file, &e)),
        }
    }

    /// `failure` to remove the file at `path` from `folder`, unless the
    /// file is no longer there.
    fn not_removed(&mut self, folder: &CheckedDir, path: &Path, failure: Failure) {
        let gone = path.file_name().is_some_and(|name| {
            folder
                .stat(name)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        });
        if gone {
            log::debug!("{} has gone since it was listed", path.display());
        } else {
            self.failed.push(failure);
        }
    }

    /// The failure of the files it could not remove, the first named, each
    /// other one on a line of stderr; none when it removed every one.
    fn failure(&mut self) -> Option<Failure> {
        let mut failed = std::mem::take(&mut self.failed).into_iter();
        let first = failed.next()?;
        let others = failed.len();
        for other in failed {
            log::warn!("{}", other.message);
        }
        let (message, files) = match others {
            0 => (first.message, "file"),
            1 => (format!("{}, and 1 more file", first.message), "files"),
            n => (
                format!("{}, and {} more files", first.message, thousands(n as u64)),
                "files",
            ),
        };
        Some(
            Failure::new(Exit::Runtime, "io_error", message)
                .hint(format!(
                    "Remove the {files} by hand, then run duscope scans --prune again"
                ))
                .reported(),
        )
    }
}

/// The index directory's folder `name`, of `what`, opened once for
/// `--prune` to remove files through: `None` where it is no directory.
/// It is opened from `/` one component at a time without following a link
/// (`duscope_walk::CheckedDir`, as `clean --permanent` opens a directory),
/// after the index directory is resolved, so a folder swapped for a link
/// later leads no removal elsewhere. One that is a symbolic link already
/// is refused, with `hint`.
fn folder(dir: &Path, name: &str, what: &str, hint: &str) -> Result<Option<CheckedDir>, Failure> {
    let path = dir.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(Failure::new(
                Exit::Runtime,
                "refused_path",
                format!(
                    "{} is a symbolic link, not the index directory's own folder of {what}",
                    path.display()
                ),
            )
            .hint(hint));
        }
        Ok(meta) if meta.is_dir() => {}
        _ => return Ok(None),
    }
    let failed = |why: String| {
        Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot open {}: {why}", path.display()),
        )
        .hint("Run duscope scans --prune again")
    };
    let real = fs::canonicalize(dir).map_err(|e| failed(e.to_string()))?;
    CheckedDir::open(&real.join(name))
        .map(Some)
        .map_err(|e| match e {
            RemoveError::Changed { .. } => failed("it changed while it was opened".to_owned()),
            RemoveError::Io { source, .. } => failed(source.to_string()),
            other => failed(other.to_string()),
        })
}

/// A file `--prune` removes: where it was listed, and its device and inode,
/// size and age as the listing read them, without following a link.
struct Found {
    path: PathBuf,
    ident: (u64, u64),
    bytes: u64,
    age: Option<Duration>,
}

impl Found {
    /// `entry` of a folder `--prune` reads, when it is a regular file.
    fn regular(entry: &fs::DirEntry) -> Option<Found> {
        let meta = entry.metadata().ok().filter(fs::Metadata::is_file)?;
        Some(Found::of(entry.path(), &meta))
    }

    /// The file at `path`.
    fn at(path: &Path) -> std::io::Result<Found> {
        fs::symlink_metadata(path).map(|meta| Found::of(path.to_owned(), &meta))
    }

    fn of(path: PathBuf, meta: &fs::Metadata) -> Found {
        Found {
            path,
            ident: (meta.dev(), meta.ino()),
            bytes: meta.len(),
            age: meta
                .modified()
                .ok()
                .and_then(|modified| SystemTime::now().duration_since(modified).ok()),
        }
    }

    /// Whether it was last modified longer than `age` ago.
    fn older_than(&self, age: Duration) -> bool {
        self.age.is_some_and(|elapsed| elapsed > age)
    }
}

/// Removes `file` from `folder`, as a row of `--prune`'s listing: by its
/// name, through the folder's descriptor, and only while that name is the
/// file listed, its device and inode the listing's. What a link swapped in
/// for the folder leads to is never reached, and a file replaced since the
/// listing stays.
fn remove(
    folder: &CheckedDir,
    file: &Found,
    kind: &'static str,
    id: Option<String>,
) -> Result<PrunedEntry, Failure> {
    let name = file.path.file_name().unwrap_or_default();
    duscope_walk::unlink_checked(folder, name, file.ident, &mut 0).map_err(|e| match e {
        RemoveError::Changed { .. } => not_removed(
            &file.path,
            &"it has gone or been replaced since it was listed",
        ),
        RemoveError::Io { source, .. } => not_removed(&file.path, &source),
        other => not_removed(&file.path, &other),
    })?;
    Ok(PrunedEntry {
        path: file.path.to_string_lossy().into_owned(),
        kind,
        id,
        size_bytes: file.bytes,
    })
}

/// `--prune`'s failure to remove the file at `path`, for `why`.
fn not_removed(path: &Path, why: &dyn std::fmt::Display) -> Failure {
    Failure::new(
        Exit::Runtime,
        "io_error",
        format!("cannot remove {}: {why}", path.display()),
    )
    .hint("Remove the file by hand, then run duscope scans --prune again")
}

/// The files of writes that will not finish, each write's temporary file
/// and the lock file beside it, `<temporary>.lock`, which its writer makes
/// and locks before the temporary file and removes after it
/// (`duscope_core::index::writer`'s `hold`); either may be missing. Regular
/// files with the names the index writer gives them, whose writer's process
/// is gone or that are all older than a day, and whose lock file's lock no
/// process holds ([`Stray::look`]). Nothing else in `scans` is taken.
fn stray_temporaries(dir: &Path) -> Vec<Stray> {
    let scans = dir.join("scans");
    let Ok(entries) = fs::read_dir(&scans) else {
        return Vec::new();
    };
    let mut writes: BTreeMap<String, Stray> = BTreeMap::new();
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let Some((temporary, pid, lock)) = name.to_str().and_then(writer_file) else {
            continue;
        };
        let Some(file) = Found::regular(&entry) else {
            continue;
        };
        let write = writes.entry(temporary.to_owned()).or_insert_with(|| Stray {
            pid,
            lock_path: scans.join(format!("{temporary}.lock")),
            temporary: None,
            lock: None,
            held: None,
        });
        if lock {
            write.lock = Some(file);
        } else {
            write.temporary = Some(file);
        }
    }
    writes.into_values().filter_map(Stray::look).collect()
}

/// The files of one write in `scans` ([`stray_temporaries`]).
struct Stray {
    /// Its writer's process id, as the names hold it.
    pid: u32,
    /// Where its lock file is, listed or not.
    lock_path: PathBuf,
    temporary: Option<Found>,
    lock: Option<Found>,
    /// The lock file, opened under the shared lock [`Stray::look`] took,
    /// held until the files are removed ([`Stray::remove`]).
    held: Option<fs::File>,
}

impl Stray {
    /// The write, when its files are a stray's: its writer's process id
    /// names no process here, or each of its files is older than a day, and
    /// no process holds the lock of its lock file. That lock tells a writer
    /// still at work wherever it runs, on another system sharing the
    /// directory, or in another PID namespace, whose process id says
    /// nothing here; a lock refused with `EACCES`, as a CIFS (SMB) mount
    /// refuses one another holds, is held
    /// (`duscope_core::index::writer::tried`). The lock file is looked at by
    /// its name, listed or not, as a regular file alone, no link followed and
    /// no FIFO opened (`duscope_walk::open_regular`), under a shared lock,
    /// taken at once or not at all, which is held until the files are
    /// removed ([`Stray::remove`]): a writer that made its lock file a moment
    /// before takes its own lock only once that file is removed, and then
    /// sees it removed and makes another, or, its tries spent, removes it
    /// and makes another, which the removal, of the file looked at, leaves.
    /// Where the lock tells nothing, there being no lock file (a write of an
    /// earlier duscope, which made none, or one whose lock file was not
    /// made), the file not opened, or a filesystem that takes no locks, the
    /// writer's process id and the files' age decide alone.
    fn look(mut self) -> Option<Stray> {
        use duscope_core::index::writer::{Tried, tried};
        let day = Duration::from_secs(TEMP_HOURS * 3600);
        let old = self
            .temporary
            .iter()
            .chain(&self.lock)
            .all(|file| file.older_than(day));
        if duscope_walk::process_alive(self.pid) && !old {
            return None;
        }
        match duscope_walk::open_regular(&self.lock_path) {
            Ok(file) => match tried(file.try_lock_shared()) {
                Tried::Taken => self.held = Some(file),
                Tried::Held => return None,
                Tried::Failed(e) => log::debug!(
                    "{} tells nothing of its writer: {e}",
                    self.lock_path.display()
                ),
            },
            Err(e) => log::debug!(
                "{} tells nothing of its writer: {e}",
                self.lock_path.display()
            ),
        }
        Some(self)
    }

    /// Removes the write's files with `remove`, which says whether a file
    /// is gone from its name: the temporary file first, then the lock file
    /// once the temporary file is gone, so that no temporary file is ever
    /// left without the lock file that keeps it. Then the lock is let go.
    /// (`DUSCOPE_TEST_LOCK_PAUSE_MS` holds a debug build here first:
    /// `duscope_core::index::writer::lock_pause`.)
    fn remove(self, mut remove: impl FnMut(&Found) -> bool) {
        duscope_core::index::writer::lock_pause(&self.lock_path);
        if self.temporary.as_ref().is_none_or(&mut remove)
            && let Some(lock) = &self.lock
        {
            remove(lock);
        }
        drop(self.held);
    }
}

/// Removes from the index directory `dir`'s `scans` the files of writes
/// that will not finish ([`stray_temporaries`]), each as `--prune` removes
/// one: what every save does first, and an MCP server as it starts and
/// after each call ([`trim_served`]), so that a write a signal or a crash
/// cut short leaves its files no longer than the next save or server.
/// What cannot be removed, a `scans` that is a symbolic link included, is
/// logged, and fails nothing.
pub fn sweep_temporaries(dir: &Path) {
    let strays = stray_temporaries(dir);
    if strays.is_empty() {
        return;
    }
    let scans = match folder(dir, "scans", "saved scans", "") {
        Ok(Some(scans)) => scans,
        Ok(None) => return,
        Err(failure) => {
            log::warn!(
                "cannot remove the temporary files of writes that will not finish: {}",
                failure.message
            );
            return;
        }
    };
    for stray in strays {
        stray.remove(|file| match remove(&scans, file, "temporary", None) {
            Ok(row) => {
                log::info!(
                    "removed {} ({} bytes), a file of a write that will not finish",
                    row.path,
                    row.size_bytes
                );
                true
            }
            Err(failure) => moved_on(&scans, file).unwrap_or_else(|| {
                log::warn!("{}", failure.message);
                false
            }),
        });
    }
}

/// Why `file`, a file of a write listed in `folder`, could not be removed,
/// when that is no failure: it has gone since it was listed (`Some(true)`),
/// as another sweep removes it, or its name has another file
/// (`Some(false)`), as a writer whose lock file a sweep's look held through
/// every try removes that file and makes another, which keeps the write's
/// files. Each is logged at debug level. `None` where the name still has
/// the file listed, or cannot be read.
fn moved_on(folder: &CheckedDir, file: &Found) -> Option<bool> {
    let name = file.path.file_name()?;
    match folder.stat(name) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            log::debug!("{} has gone since it was listed", file.path.display());
            Some(true)
        }
        Ok(now) if (now.dev, now.ino) != file.ident => {
            log::debug!(
                "{} has been made again since it was listed, and stays",
                file.path.display()
            );
            Some(false)
        }
        _ => None,
    }
}

/// The temporary file's name and its writer's process id, when `name` is a
/// name the index writer gives a file of a write: its temporary file
/// ([`temporary_pid`]), or that file's lock file, its name and `.lock`; and
/// whether it is the lock file.
fn writer_file(name: &str) -> Option<(&str, u32, bool)> {
    let (temporary, lock) = name
        .strip_suffix(".lock")
        .map_or((name, false), |temporary| (temporary, true));
    temporary_pid(temporary).map(|pid| (temporary, pid, lock))
}

/// The process id in `name` when it is a name the index writer gives its
/// temporary file (`duscope_core::index::writer`'s `write_in`):
/// `<id>.db.tmp-<pid>`, `<id>` a scan id and `<pid>` the writer's process
/// id in decimal digits, as `std::process::id()` prints it (no sign, no
/// leading zero).
fn temporary_pid(name: &str) -> Option<u32> {
    let (id, pid) = name.split_once(".db.tmp-")?;
    ScanId::parse(id)?;
    if pid.starts_with('0') || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid.parse().ok()
}

/// The spill files (`out/` under the index directory) older than a week:
/// regular files with the names a spill is given, and nothing else.
fn old_spills(dir: &Path) -> Vec<Found> {
    let Ok(entries) = fs::read_dir(dir.join("out")) else {
        return Vec::new();
    };
    let mut files: Vec<Found> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_str().is_some_and(is_spill_name))
        .filter_map(|entry| Found::regular(&entry))
        .filter(|file| file.older_than(Duration::from_secs(KEEP_DAYS * 86_400)))
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// Marks the scan `id`, just saved in the index directory `dir` by a verb an
/// MCP tool runs, as the server's own: an empty file named `id` in the index
/// directory's `mcp`, made, as `out` is, the owner's alone where it is
/// missing, and opened once without following a link; the mark is made
/// through it, only where nothing is at the name. A scan without a mark is a
/// person's, which a server never removes ([`trim_served`]); one that cannot
/// be marked stays so, and the reason is logged.
pub fn mark_served(dir: &Path, id: &ScanId) {
    let name = id.to_string();
    let marks = dir.join(SERVED_MARKS);
    let failed = |e: std::io::Error| {
        Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot mark {}: {e}", marks.join(&name).display()),
        )
    };
    let marked = open_own(&marks, MARKS, "Remove the link", failed).and_then(|folder| {
        duscope_walk::create_checked(&folder, OsStr::new(&name))
            .map(drop)
            .map_err(failed)
    });
    if let Err(failure) = marked {
        log::warn!(
            "the scan {id} is left to scans --prune, as a person's: {}",
            failure.message
        );
    }
}

/// Renews the mark of the scan `id` in the index directory `dir`, a scan an
/// MCP tool has just handed back again rather than saved (`duscope_scan`'s
/// `max_age`): the mark is made again, so that [`trim_served`], which keeps
/// the newest marks, keeps the scans last handed to a client. A scan without
/// a mark is a person's, and stays unmarked; one whose mark cannot be made
/// again is logged.
pub fn renew_served(dir: &Path, id: &str) {
    let Some(scan) = ScanId::parse(id) else {
        return;
    };
    let Some(mark) = newest_first(dir, SERVED_MARKS, |name| name == id).pop() else {
        return;
    };
    let removed = folder(dir, SERVED_MARKS, MARKS, "").and_then(|marks| match marks {
        Some(marks) => remove(&marks, &mark, "mark", Some(id.to_owned())).map(|_| true),
        None => Ok(false),
    });
    match removed {
        Ok(true) => mark_served(dir, &scan),
        Ok(false) => {}
        Err(failure) => log::warn!(
            "cannot renew the mark of the scan {id}: {}",
            failure.message
        ),
    }
}

/// What an MCP server keeps of what its tools left in the index directory
/// `dir`, run as it starts and after each call: of its spills (named `mcp-`
/// before the verb, [`is_served_spill_name`]) the newest, at most
/// [`SERVED_SPILLS`] and [`SERVED_SPILL_BYTES`] together, the newest always;
/// of the scans its tools saved (marked, [`mark_served`]) the newest
/// [`SERVED_SCANS`]. The rest go, the oldest by modification time first,
/// each scan with its mark, and so does a mark whose scan is gone. Every
/// other file stays: a person's scans and spills, whatever their age, are
/// `scans --prune`'s. Each file is removed as `--prune` removes one, through
/// its folder opened once and only while it is the file listed; what cannot
/// be removed, a folder that is a symbolic link included, is logged, and
/// fails no call. The temporary files of writes that will not finish go
/// first, as before a save ([`sweep_temporaries`]).
pub fn trim_served(dir: &Path) {
    sweep_temporaries(dir);
    let mut removed: Vec<PrunedEntry> = Vec::new();
    let fail = |failure: Failure| {
        log::warn!(
            "cannot trim what MCP tools left in {}: {}",
            dir.display(),
            failure.message
        );
    };
    match folder(dir, "out", "spills", "") {
        Ok(Some(out)) => {
            let mut bytes = 0;
            for (n, file) in newest_first(dir, "out", is_served_spill_name)
                .iter()
                .enumerate()
            {
                bytes += file.bytes;
                if n == 0 || (n < SERVED_SPILLS && bytes <= SERVED_SPILL_BYTES) {
                    continue;
                }
                match remove(&out, file, "spill", None) {
                    Ok(row) => removed.push(row),
                    Err(failure) => fail(failure),
                }
            }
        }
        Ok(None) => {}
        Err(failure) => fail(failure),
    }
    let folders = folder(dir, SERVED_MARKS, MARKS, "")
        .and_then(|marks| Ok((marks, folder(dir, "scans", "saved scans", "")?)));
    match folders {
        Ok((Some(marks), scans)) => {
            let mut kept = 0;
            for mark in newest_first(dir, SERVED_MARKS, |name| ScanId::parse(name).is_some()) {
                let id = mark.path.file_name().and_then(OsStr::to_str);
                let id = id.unwrap_or_default().to_owned();
                // A scan kept keeps its mark; a mark without its scan goes.
                if let Some(index) = saved_index(dir, &id) {
                    if kept < SERVED_SCANS {
                        kept += 1;
                        continue;
                    }
                    let Some(scans) = &scans else { continue };
                    match remove(scans, &index, "index", Some(id.clone())) {
                        Ok(row) => removed.push(row),
                        Err(failure) => {
                            fail(failure);
                            continue;
                        }
                    }
                }
                if let Err(failure) = remove(&marks, &mark, "mark", Some(id)) {
                    fail(failure);
                }
            }
        }
        Ok((None, _)) => {}
        Err(failure) => fail(failure),
    }
    for row in &removed {
        log::info!(
            "removed {} ({} bytes), past what the MCP server keeps",
            row.path,
            row.size_bytes
        );
    }
}

/// The saved scan `id` in the index directory `dir`, a regular file.
fn saved_index(dir: &Path, id: &str) -> Option<Found> {
    let path = dir.join("scans").join(format!("{id}.db"));
    let meta = fs::symlink_metadata(&path).ok()?;
    meta.is_file().then(|| Found::of(path, &meta))
}

/// The regular files of the index directory `dir`'s folder `name` whose
/// names `pick` picks, the newest first by modification time, then by name;
/// one dated in the future counts as the newest.
fn newest_first(dir: &Path, name: &str, pick: impl Fn(&str) -> bool) -> Vec<Found> {
    let Ok(entries) = fs::read_dir(dir.join(name)) else {
        return Vec::new();
    };
    let mut files: Vec<Found> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_str().is_some_and(&pick))
        .filter_map(|entry| Found::regular(&entry))
        .collect();
    files.sort_by(|a, b| {
        a.age
            .unwrap_or_default()
            .cmp(&b.age.unwrap_or_default())
            .then_with(|| b.path.cmp(&a.path))
    });
    files
}

/// `--check`.
fn check(
    dir: &Path,
    selector: &str,
    trust: &[PathBuf],
    now: i64,
    output: &Output,
) -> Result<(), Failure> {
    let selector = super::source::selector(selector, "--check", "check")?;
    let cwd = std::env::current_dir().map_err(|e| {
        Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot read the working directory: {e}"),
        )
    })?;
    let q = ScanQuery {
        index_dir: dir,
        path: None,
        cwd: &cwd,
        max_age_ns: i64::MAX,
        now,
        trust,
    };
    let Some(resolved) = resolve_scan(&selector, &q, scanned)
        .map_err(super::source::resolve_failure("--check", "check"))?
    else {
        return Err(Failure::new(
            Exit::NotFound,
            "scan_not_found",
            format!(
                "no saved scan holds {}{}",
                cwd.display(),
                older_skipped(Some(dir))
            ),
        )
        .hint("Run duscope scans to list the saved scans"));
    };
    let index = resolved.index;
    let problems = index.quick_check().map_err(core_failure)?;
    if let Some(first) = problems.first() {
        return Err(Failure::new(
            Exit::Index,
            "index_corrupt",
            format!(
                "the saved scan {} is damaged: {first} ({} problems in {})",
                index.meta().scan_id,
                problems.len(),
                index.file().display()
            ),
        )
        .hint(format!(
            "Run duscope scan --save {} to measure the tree again",
            index.root_path().display()
        )));
    }
    // The index directory changes with every save into it: a scan of a
    // tree that holds it would otherwise never be fresh.
    let real = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
    let leave_out = index_spellings(&real, index.root_path(), |path| {
        fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    });
    let swept = check::checked(&index, &leave_out).map_err(core_failure)?;
    let stale = swept.stale();
    let id = index.meta().scan_id.to_string();
    let root = index.root_path().to_string_lossy().into_owned();
    let entry = CheckedEntry {
        id: id.clone(),
        index_path: index.file().to_string_lossy().into_owned(),
        quick_check: "ok",
        structurally_stale: stale,
    };
    let dirs = thousands(swept.dir_count);
    let footer = match &swept.first_changed {
        Some(first) if stale => format!(
            "{} of {dirs} directories changed since the scan, {} first",
            thousands(swept.changed_count),
            first.display()
        ),
        _ if stale => format!("the saved scan {id} holds no directory to compare with its tree"),
        _ => format!("the saved scan {id} is sound, and its {dirs} directories are unchanged"),
    };
    let mut checked = listing("scans --check", dir, vec![entry]);
    checked.ok = !stale;
    // An import has no scan options to scan with again: a new scan of its
    // root renews it.
    let renewable = scanned(&index);
    if let Some(mut hints) = Hints::new(Some(&id), Some(index.file())) {
        let root = Some(root.as_str());
        checked.next = match (stale, renewable) {
            (true, true) => hints.run("rescan", root, &[]).done(),
            (true, false) => Vec::new(),
            (false, _) => hints.run("summary", root, &[]).run("top", root, &[]).done(),
        };
    }
    output.listing(&checked, &footer)?;
    if !stale {
        return Ok(());
    }
    // The row says so already; the failure goes to stderr with the exit.
    Err(Failure::new(
        Exit::Runtime,
        "index_stale",
        format!("the saved scan {id} is stale: its tree changed since it was taken"),
    )
    .hint(if renewable {
        format!(
            "Run {} to measure the tree again",
            next::command("rescan", None, &[], &id, index.file())
        )
    } else {
        format!("Run duscope scan --save {root} to measure the tree again")
    })
    .reported())
}

/// The spellings of the index directory, `real` (canonical), that the sweep
/// of a scan rooted at `root` leaves out: `real` itself, and the ones
/// `root` spells, told apart by device and inode (`ident`), since a root
/// may reach the index directory by another path than its canonical one (a
/// bind mount on Linux; on macOS the Data volume's own path,
/// `/System/Volumes/Data/...`, which `realpath` keeps). Where a directory
/// at or above `real` is the root, the index directory under the root is
/// spelled from the root; where a directory at or above the root is the
/// index directory, it is spelled as the root spells it.
fn index_spellings(
    real: &Path,
    root: &Path,
    ident: impl Fn(&Path) -> Option<(u64, u64)>,
) -> Vec<PathBuf> {
    let mut spellings = vec![real.to_owned()];
    let same = |a: &Path, b: Option<(u64, u64)>| b.is_some() && ident(a) == b;
    let root_ident = ident(root);
    if let Some(at) = real.ancestors().find(|above| same(above, root_ident))
        && let Ok(under) = real.strip_prefix(at)
    {
        spellings.push(if under.as_os_str().is_empty() {
            root.to_owned()
        } else {
            root.join(under)
        });
    }
    let real_ident = ident(real);
    if let Some(at) = root.ancestors().find(|above| same(above, real_ident)) {
        spellings.push(at.to_owned());
    }
    spellings.sort();
    spellings.dedup();
    spellings
}

/// The listing envelope of `rows`.
fn listing<T>(command: &'static str, dir: &Path, rows: Vec<T>) -> Listing<T> {
    let count = rows.len() as u64;
    Listing {
        ok: true,
        schema_version: SCHEMA_VERSION,
        tool: Tool::CURRENT,
        query: ListingQuery {
            command,
            index_dir: dir.to_string_lossy().into_owned(),
        },
        entries: rows,
        returned_count: count,
        total_count: count,
        truncated: false,
        next_cursor: None,
        warnings: Vec::new(),
        next: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use duscope_core::index::ScanId;
    use duscope_testkit::TestEnv;

    use super::{Found, Pruned, folder, index_spellings, old_spills, remove, saved, trim_served};

    /// Writes a spill at `path`, last modified eight days ago.
    fn old_spill(path: &Path) {
        fs::write(path, b"{}").unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400))
            .unwrap();
    }

    #[test]
    fn p5_sec_01_prune_removes_through_the_folder_it_opened_never_a_link_swapped_in() {
        let env = TestEnv::new();
        let dir = env.index_dir();
        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();
        let name = "fresh-top-20300101T000000Z.json";
        old_spill(&out.join(name));
        let opened = folder(&dir, "out", "spills", "").unwrap().unwrap();
        let ours = old_spills(&dir);
        // `out` moved aside once opened, and in its place a link to a
        // folder holding a spill of the same name, as old.
        let elsewhere = env.tmp_dir().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        old_spill(&elsewhere.join(name));
        let aside = dir.join("out.aside");
        fs::rename(&out, &aside).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &out).unwrap();
        // The listing goes by path, through the link, and finds their file:
        // not the one at that name in the folder opened, so nothing goes.
        let theirs = old_spills(&dir);
        assert_eq!(theirs.len(), 1);
        let failure = remove(&opened, &theirs[0], "spill", None).err().unwrap();
        assert_eq!(failure.code, "io_error");
        assert_eq!(
            failure.message,
            format!(
                "cannot remove {}: it has gone or been replaced since it was listed",
                out.join(name).display()
            )
        );
        assert!(elsewhere.join(name).exists() && aside.join(name).exists());
        // Listed before the swap: removed from the folder opened, where it
        // is, and theirs stays.
        let row = remove(&opened, &ours[0], "spill", None).unwrap();
        assert_eq!(row.path, out.join(name).to_str().unwrap());
        assert!(!aside.join(name).exists());
        assert!(elsewhere.join(name).exists());
    }

    /// Makes a file of `bytes` at `path`, sparse, last modified `ago` seconds
    /// ago (in the future when negative).
    fn aged(path: &Path, bytes: u64, ago: i64) {
        let file = File::create(path).unwrap();
        file.set_len(bytes).unwrap();
        let now = SystemTime::now();
        let at = if ago >= 0 {
            now - Duration::from_secs(ago.unsigned_abs())
        } else {
            now + Duration::from_secs(ago.unsigned_abs())
        };
        file.set_modified(at).unwrap();
    }

    /// The names in the index directory's folder `name`, sorted.
    fn names(dir: &Path, name: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir.join(name))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// P5-MCP-02: a server keeps of its spills the newest within 64 MiB
    /// together, and the newest always, however long; one dated in the
    /// future counts as the newest; a person's spills and every other file,
    /// old or large, stay.
    #[test]
    fn p5_mcp_02_trim_keeps_the_newest_served_spills_within_64_mib() {
        let env = TestEnv::new();
        let dir = env.index_dir();
        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();
        let spill = |n: u32| format!("fresh-mcp-query-20261001T0000{n:02}Z.json");
        // Five of 20 MiB, a minute apart, the fifth dated an hour ahead.
        for n in 0..4 {
            aged(&out.join(spill(n)), 20 << 20, 600 - 60 * i64::from(n));
        }
        aged(&out.join(spill(4)), 20 << 20, -3_600);
        aged(
            &out.join("fresh-query-20200101T000000Z.json"),
            900 << 20,
            86_400,
        );
        aged(&out.join("notes.txt"), 1, 86_400);
        trim_served(&dir);
        assert_eq!(
            names(&dir, "out"),
            [
                "fresh-mcp-query-20261001T000002Z.json".to_owned(),
                "fresh-mcp-query-20261001T000003Z.json".to_owned(),
                "fresh-mcp-query-20261001T000004Z.json".to_owned(),
                "fresh-query-20200101T000000Z.json".to_owned(),
                "notes.txt".to_owned(),
            ]
        );
        // One spill past the bytes alone: the newest stays.
        aged(&out.join(spill(5)), 100 << 20, -7_200);
        trim_served(&dir);
        let served: Vec<String> = names(&dir, "out")
            .into_iter()
            .filter(|name| name.contains("-mcp-"))
            .collect();
        assert_eq!(served, [spill(5)]);
    }

    /// P5-MCP-02: a server keeps the newest 8 of the scans its tools saved,
    /// each with its mark, removes the rest with theirs and a mark whose
    /// scan is gone, and never a scan without a mark, a person's.
    #[test]
    fn p5_mcp_02_trim_keeps_the_newest_8_marked_scans_and_every_unmarked_one() {
        let env = TestEnv::new();
        let dir = env.index_dir();
        let (scans, marks) = (dir.join("scans"), dir.join("mcp"));
        fs::create_dir_all(&scans).unwrap();
        fs::create_dir_all(&marks).unwrap();
        let id = |n: u32| format!("{n:012x}");
        for n in 0..10 {
            let ago = 1_000 - 10 * i64::from(n);
            aged(&scans.join(format!("{}.db", id(n))), 4096, ago);
            aged(&marks.join(id(n)), 0, ago);
        }
        // A person's scans, the oldest of all and the newest.
        aged(&scans.join("aaaaaaaaaaaa.db"), 4096, 86_400);
        aged(&scans.join("bbbbbbbbbbbb.db"), 4096, 0);
        // A mark alone, the newest; a mark of a scan that is no regular file;
        // a file that is no mark.
        aged(&marks.join("cccccccccccc"), 0, 0);
        fs::create_dir(scans.join("dddddddddddd.db")).unwrap();
        aged(&marks.join("dddddddddddd"), 0, 0);
        aged(&marks.join("notes.txt"), 0, 86_400);
        trim_served(&dir);
        let mut kept = vec![
            "aaaaaaaaaaaa.db".to_owned(),
            "bbbbbbbbbbbb.db".to_owned(),
            "dddddddddddd.db".to_owned(),
        ];
        kept.extend((2..10).map(|n| format!("{}.db", id(n))));
        kept.sort();
        assert_eq!(names(&dir, "scans"), kept);
        let mut marked: Vec<String> = (2..10).map(id).collect();
        marked.push("notes.txt".to_owned());
        assert_eq!(names(&dir, "mcp"), marked);
        // Nothing to do the second time.
        trim_served(&dir);
        assert_eq!(names(&dir, "scans"), kept);
        assert_eq!(names(&dir, "mcp"), marked);
    }

    /// P5-MCP-02: an index directory without `out`, `scans` or `mcp`, or
    /// with one a symbolic link, is left as it is, and the trim fails nothing.
    #[test]
    fn p5_mcp_02_trim_follows_no_link_and_needs_no_folder() {
        let env = TestEnv::new();
        let dir = env.index_dir();
        fs::create_dir_all(&dir).unwrap();
        trim_served(&dir);
        let elsewhere = env.tmp_dir().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        for n in 0..20 {
            aged(
                &elsewhere.join(format!("fresh-mcp-query-20261001T0000{n:02}Z.json")),
                1,
                i64::from(n),
            );
        }
        std::os::unix::fs::symlink(&elsewhere, dir.join("out")).unwrap();
        trim_served(&dir);
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 20);
    }

    /// P5-CLI-11: `--prune` passes over a file gone since it was listed, as
    /// another prune or an MCP server's trim leaves it, removes the rest,
    /// and fails for one replaced since, which stays; the failure, reported
    /// after the listing, names it.
    #[test]
    fn p5_cli_11_prune_passes_over_a_file_gone_since_it_was_listed() {
        let env = TestEnv::new();
        let dir = env.index_dir();
        let scans = dir.join("scans");
        fs::create_dir_all(&scans).unwrap();
        let paths: Vec<PathBuf> = (0..4).map(|n| scans.join(format!("{n:012x}.db"))).collect();
        for path in &paths {
            fs::write(path, b"an index").unwrap();
        }
        let opened = folder(&dir, "scans", "saved scans", "").unwrap().unwrap();
        let listed: Vec<Found> = paths.iter().map(|p| Found::at(p).unwrap()).collect();
        // Gone since it was listed: the second, and the fourth, which goes
        // by its path. The third replaced, by a file made while it was there.
        fs::remove_file(&paths[1]).unwrap();
        let other = scans.join("other");
        fs::write(&other, b"another index").unwrap();
        fs::rename(&other, &paths[2]).unwrap();
        fs::remove_file(&paths[3]).unwrap();
        let mut pruned = Pruned::default();
        for found in &listed[..3] {
            pruned.take(&opened, found, "index", None);
        }
        let fourth = ScanId::parse(&format!("{:012x}", 3)).unwrap();
        pruned.take_scan(&opened, &paths[3], &fourth);
        let removed: Vec<&str> = pruned.removed.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(removed, [paths[0].to_str().unwrap()]);
        assert!(paths[2].exists());
        let message = format!(
            "cannot remove {}: it has gone or been replaced since it was listed",
            paths[2].display()
        );
        let failure = pruned.failure().unwrap();
        assert_eq!(
            (failure.code, failure.message.as_str(), failure.reported),
            ("io_error", message.as_str(), true)
        );
        assert_eq!(
            failure.hint.as_deref(),
            Some("Remove the file by hand, then run duscope scans --prune again")
        );
        assert!(pruned.failure().is_none());
    }

    /// P5-CLI-11: a file gone between the folder's listing and its open,
    /// as a listing racing a prune or an MCP server's trim meets it, is
    /// passed over, not reported as a file that cannot be read; one that is
    /// there and cannot be read still is.
    #[test]
    fn p5_cli_11_a_file_gone_before_its_open_is_passed_over() {
        let env = TestEnv::new();
        let scans = env.index_dir().join("scans");
        fs::create_dir_all(&scans).unwrap();
        let gone = scans.join("00000000000a.db");
        let junk = scans.join("00000000000b.db");
        fs::write(&gone, b"an index").unwrap();
        fs::write(&junk, b"not an index").unwrap();
        let listed = [
            (ScanId::parse("00000000000a").unwrap(), gone.clone()),
            (ScanId::parse("00000000000b").unwrap(), junk.clone()),
        ];
        fs::remove_file(&gone).unwrap();
        let read = saved(&listed);
        assert!(read.scans.is_empty() && read.older.is_empty());
        let unread: Vec<&str> = read.unread.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(unread, ["00000000000b"]);
        assert!(read.unread[0].1.contains(&junk.display().to_string()));
    }

    /// P5-CLI-11: the index directory is left out of a sweep by the
    /// spelling the scan's root gives it, told by device and inode: under a
    /// root that is another path to one of its ancestors, and as a root's
    /// ancestor that is another path to it.
    #[test]
    fn p5_cli_11_the_index_directory_is_left_out_as_the_root_spells_it() {
        let real = Path::new("/home/me/.cache/duscope");
        // `/srv/view` is a bind mount of `/home/me`; `/srv/cache` of the
        // index directory.
        let ident = |path: &Path| {
            let named = |p: &str| path == Path::new(p);
            Some(if named("/home/me") || named("/srv/view") {
                (1, 2)
            } else if named("/home/me/.cache/duscope") || named("/srv/cache") {
                (1, 3)
            } else if named("/") {
                (1, 1)
            } else {
                let bytes = path.to_string_lossy();
                (
                    9,
                    bytes
                        .bytes()
                        .fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(u64::from(b))),
                )
            })
        };
        let spellings = |root: &str| index_spellings(real, Path::new(root), ident);
        assert_eq!(
            spellings("/srv/view"),
            [real, Path::new("/srv/view/.cache/duscope")]
        );
        assert_eq!(spellings("/home/me"), [real]);
        assert_eq!(spellings("/"), [real]);
        assert_eq!(
            spellings("/srv/cache/scans"),
            [real, Path::new("/srv/cache")]
        );
        assert_eq!(spellings("/srv/cache"), [real, Path::new("/srv/cache")]);
        assert_eq!(spellings("/elsewhere/tree"), [real]);
        // Nothing to tell them by: the canonical spelling alone.
        assert_eq!(
            index_spellings(real, Path::new("/srv/view"), |_| None),
            [real]
        );
    }
}
