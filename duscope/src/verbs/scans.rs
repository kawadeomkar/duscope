//! `scans`: the saved scans under the index directory, listed newest
//! first (with PATHs, those of the directories named and of directories
//! under them); with `--prune`, the ones past keeping removed, and the
//! temporary and spill files left behind; with `--check`, one checked for
//! damage and for changes to its tree.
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
//! it is still the file listed. `--check` runs `PRAGMA quick_check`, a
//! damaged file exiting 5 (`index_corrupt`), then sweeps every directory
//! the scan holds (`duscope_core::check`): one that changed since makes the
//! scan `structurally_stale`, exiting 1 (`index_stale`) with the row
//! printed. The index directory, which the save itself wrote to, is left
//! out of the sweep with everything under it, but never the scan's root.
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
    CheckedEntry, Listing, ListingQuery, PrunedEntry, SCHEMA_VERSION, SavedScanEntry, Tool,
};
use duscope_core::index::{Index, ScanId, older_major};
use duscope_core::query::{
    ScanQuery, ScanSelector, TreeView, clock, index_files, resolve_scan, shortest_prefix,
    timegrammar,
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

/// How long `--prune` keeps a temporary file whose writer still runs.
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

/// The saved scans among `files` that can be read, newest first, and those
/// of an older index version ([`older_major`]), which no lookup reads; a
/// line on stderr for each file that cannot be read.
fn saved(files: &[(ScanId, PathBuf)]) -> (Vec<Index>, Vec<(ScanId, PathBuf)>) {
    let mut older = Vec::new();
    let mut scans: Vec<Index> = files
        .iter()
        .filter_map(|(id, file)| match Index::open(file) {
            Ok(index) => {
                // The root's row gives the listing its totals; a file whose
                // rows cannot be read is left to --check.
                let _ = index.node(0);
                match index.failure() {
                    None => Some(index),
                    Some(e) => {
                        log::warn!("cannot read the index {}: {e}", file.display());
                        None
                    }
                }
            }
            Err(e) => {
                log::warn!("{e}");
                if let CoreError::IndexVersion { found, .. } = &e
                    && older_major(found)
                {
                    older.push((id.clone(), file.clone()));
                }
                None
            }
        })
        .collect();
    scans.sort_by(|a, b| {
        (b.meta().started_at, &b.meta().scan_id).cmp(&(a.meta().started_at, &a.meta().scan_id))
    });
    (scans, older)
}

/// The listing of saved scans: every one, or with `paths`, those whose
/// root is one of them or lies under one.
fn list(dir: &Path, paths: &[PathBuf], output: &Output) -> Result<(), Failure> {
    // People see each id's shortest prefix among every index file, so the
    // prefix they type to --scan names this one.
    let files = index_files(dir).map_err(core_failure)?;
    let (mut scans, older) = saved(&files);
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
        scans.retain(|index| under.iter().any(|p| index.root_path().starts_with(p)));
    }
    // An MCP tool call lists only what its roots let it read: not a scan
    // that followed symbolic links, which may hold trees outside them.
    if let Some(roots) = super::mcp::bound_roots() {
        scans.retain(|index| roots.scan_visibility(index) != Visibility::Hidden);
    }
    let ids: Vec<&str> = files.iter().map(|(id, _)| id.as_str()).collect();
    let entries: Vec<SavedScanEntry> = scans
        .iter()
        .map(|index| {
            let meta = index.meta();
            let root = index.node(0);
            let id = meta.scan_id.to_string();
            SavedScanEntry {
                short_id: shortest_prefix(&id, &ids).to_owned(),
                id,
                root: index.root_path().to_string_lossy().into_owned(),
                started_at: iso8601(meta.started_at),
                finished_at: iso8601(meta.finished_at),
                attrs: match index.attrs() {
                    Attrs::Basic => "basic",
                    Attrs::Full => "full",
                },
                entry_count: u64::from(index.len()),
                allocated_bytes: root.allocated,
                apparent_bytes: root.apparent,
                file_count: root.file_count,
                dir_count: root.dir_count,
                parent_scan_id: meta.parent_scan_id.clone(),
                source: meta.source.clone(),
                index_version: index.version().to_owned(),
                index_bytes: fs::metadata(index.file()).map_or(0, |m| m.len()),
                index_path: index.file().to_string_lossy().into_owned(),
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
    if !older.is_empty() {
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
    let mut removed = Vec::new();
    let mut kept = 0u64;
    if let Some(scans) = &scans {
        // The scans of each root, newest first: the first five stay, and
        // any younger than a week. A scan dated in the future is neither:
        // it goes.
        let mut by_root: BTreeMap<Vec<u8>, Vec<Index>> = BTreeMap::new();
        let mut future = Vec::new();
        let (indexes, older) = saved(&index_files(dir).map_err(core_failure)?);
        for index in indexes {
            if index.meta().in_the_future(now) {
                future.push(index);
                continue;
            }
            by_root
                .entry(index.meta().root.clone())
                .or_default()
                .push(index);
        }
        for indexes in by_root.into_values() {
            for (n, index) in indexes.into_iter().enumerate() {
                let age = now.saturating_sub(index.meta().finished_at);
                let young = age < DAY_NS * i64::try_from(KEEP_DAYS).unwrap_or(i64::MAX);
                if n < KEEP_NEWEST || young {
                    kept += 1;
                    continue;
                }
                removed.push(remove_scan(scans, index)?);
            }
        }
        for index in future {
            removed.push(remove_scan(scans, index)?);
        }
        // No lookup reads a scan of an older index version, and no rule
        // of keeping can: its root and times are not read.
        for (id, file) in older {
            let found = Found::at(&file).map_err(|e| not_removed(&file, &e))?;
            removed.push(remove(scans, &found, "index", Some(id.to_string()))?);
        }
        for file in stray_temporaries(dir) {
            removed.push(remove(scans, &file, "temporary", None)?);
        }
    }
    if let Some(out) = &out {
        for file in old_spills(dir) {
            removed.push(remove(out, &file, "spill", None)?);
        }
    }
    let bytes: u64 = removed.iter().map(|r| r.size_bytes).sum();
    let footer = format!(
        "removed {} files, {} · kept {} saved scans",
        thousands(removed.len() as u64),
        output.units.size(bytes),
        thousands(kept)
    );
    output.listing(&listing("scans --prune", dir, removed), &footer)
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

/// Removes the saved scan `index` from `scans`, its file closed first.
fn remove_scan(scans: &CheckedDir, index: Index) -> Result<PrunedEntry, Failure> {
    let id = index.meta().scan_id.to_string();
    let file = index.file().to_owned();
    drop(index);
    let found = Found::at(&file).map_err(|e| not_removed(&file, &e))?;
    remove(scans, &found, "index", Some(id))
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

/// The temporary files of writes that will not finish: regular files with
/// the name the index writer gives one, whose process is gone or that are
/// older than a day. Nothing else in `scans` is taken.
fn stray_temporaries(dir: &Path) -> Vec<Found> {
    let Ok(entries) = fs::read_dir(dir.join("scans")) else {
        return Vec::new();
    };
    let mut files: Vec<Found> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let pid = entry.file_name().to_str().and_then(temporary_pid)?;
            Found::regular(&entry).filter(|file| {
                !duscope_walk::process_alive(pid)
                    || file.older_than(Duration::from_secs(TEMP_HOURS * 3600))
            })
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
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
/// fails no call.
pub fn trim_served(dir: &Path) {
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
    let selector = ScanSelector::parse(selector).map_err(core_failure)?;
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
    let Some(resolved) = resolve_scan(&selector, &q, scanned).map_err(core_failure)? else {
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
    let leave_out = [fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned())];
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
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use duscope_testkit::TestEnv;

    use super::{folder, old_spills, remove, trim_served};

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
}
