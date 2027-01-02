//! `scan`, and the scan every verb of phase 1 runs: the walk into the
//! arena, then the roll-up; and the parts of the envelope that describe
//! the scan (the scan block, its warnings, the footer for people).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use duscope_core::CoreError;
use duscope_core::arena::Arena;
use duscope_core::config::{CHECKED_GLOB_TEXT, CHECKED_GLOBS, CHECKED_THREADS};
use duscope_core::envelope::{ExcludedEntry, ScanBlock, VolumeEntry, Warning};
use duscope_core::index::{IndexWriter, ScanId, ScanMeta, index_path, salt, test_turn};
use duscope_core::query::{self, ArenaView, Dataless, SizeKind, TreeView, clock, timegrammar};
use duscope_core::rescan::{self, Baseline, ScanOptions};
use duscope_core::resolve::{ResolvedPath, resolve_path};
use duscope_core::rollup::{RollUp, roll_up};
use duscope_core::rules::Caches;
use duscope_walk::glob::{Limits, Set, nesting};
use duscope_walk::{
    AtimeUpdates, Attrs, Counters, DirId, HeldRoot, IgnoreRules, NameRef, ScanEvent, Skip,
    WalkError, WalkOptions, WalkPhases, WalkSummary, walk,
};
use globset::{Glob, GlobBuilder};

use super::treemap::shell_quote;
use super::{Exit, Failure};
use crate::cli::{AttrsArg, ProviderArg, ScanArgs, WalkArgs};
use crate::out::{Output, iso8601, thousands};

/// A finished scan.
#[derive(Debug)]
pub struct Scanned {
    /// The tree, rolled up.
    pub arena: Arena,
    /// Its pre-order numbering and what charging decided.
    pub rollup: RollUp,
    /// What the walk counted.
    pub summary: WalkSummary,
    /// How long the walk and the roll-up took.
    pub elapsed: Duration,
    /// The root, absolute, symbolic links resolved: the path the walk read.
    pub root: PathBuf,
    /// The root as given.
    pub root_as_given: PathBuf,
    /// Whether `--clones` was given. Clones are counted by default, so only
    /// an explicit ask warns `clones_unavailable` on a filesystem without
    /// clone ids.
    pub clones_asked: bool,
    /// When the scan started and finished, Unix nanoseconds.
    pub started_ns: i64,
    /// When it finished.
    pub finished_ns: i64,
    /// The saved scan this one scans again (`rescan`); `None` for a fresh
    /// scan.
    pub parent: Option<ScanId>,
    /// For a rescan that read again only what changed, the directories it
    /// read; `None` for any other scan.
    pub incremental: Option<u64>,
    /// For a rescan that read again only what changed, the entries of its
    /// volatile set (`volatile_count`); `None` for any other scan.
    pub volatile: Option<u64>,
    /// Why a rescan read the whole tree although it was not asked to
    /// (`fallback_reason`); `None` for any other scan.
    pub fallback: Option<&'static str>,
    /// Where the tree came from, as `scan_meta.source` says: `scan`, or
    /// `import:<format>` for a tree another tool wrote.
    pub source: &'static str,
    /// Whether the Full Disk Access probe found the grant missing, for a
    /// root that holds the home's protected folders
    /// ([`full_disk_access_missing`]).
    pub full_disk_access_missing: bool,
    /// The flag that stopped the walk, or `import`'s read of its file:
    /// Ctrl-C's, or under an MCP tool call the call's. Set once the tree is
    /// read, it stops the index write ([`write_index`]), which then leaves
    /// nothing.
    pub stop: Arc<AtomicBool>,
    /// What the next rescan checks this scan against, recorded with its
    /// options: when the tree was last read whole, the root's path's times
    /// and the option files, each read before the walk.
    pub baseline: Baseline,
}

/// Set while `duscope mcp` serves: the Full Disk Access warning then names
/// the app that runs the server, whose grant the scan has.
static SERVING_MCP: AtomicBool = AtomicBool::new(false);

/// Marks the process as an MCP server, for the Full Disk Access warning.
pub fn serving_mcp() {
    SERVING_MCP.store(true, Ordering::Relaxed);
}

/// What the volume mounted at the root uses that the scan did not find,
/// when the root is a mount point ([`query::unaccounted`]).
pub fn unaccounted(scanned: &Scanned) -> Option<u64> {
    let volumes = scanned.arena.volumes();
    let root = volumes
        .iter()
        .find(|v| v.entered() && v.mount_point == scanned.root)?;
    let unentered: Vec<u64> = volumes
        .iter()
        .filter(|v| !v.entered())
        .map(|v| v.dev)
        .collect();
    let view = scanned.view();
    let shares = query::shares(&view.volume_roots(0), &unentered);
    let uses: Vec<query::VolumeUse<'_>> = volumes
        .iter()
        .map(|v| query::VolumeUse {
            mount_point: &v.mount_point,
            fs_type: &v.fs_type,
            total: Some(v.total_bytes).filter(|&t| t > 0),
            free: Some(v.free_bytes).filter(|_| v.total_bytes > 0),
            used: v.used_bytes.filter(|_| v.total_bytes > 0),
            entered: v.entered(),
            options: &v.options,
            found: shares
                .iter()
                .find(|s| s.dev == v.dev)
                .map_or(0, |s| s.allocated),
        })
        .collect();
    query::unaccounted(&root.mount_point, &uses)
}

/// `scan`: the root's largest entries, as `top` lists them, under the
/// scan block, or the treemap on a terminal; with `--save`, the index after
/// them, under `index_dir`, the command's ([`super::index_dir`]). A save
/// asked for needs it: with none, `scan --save` and `scan -i --save` are
/// refused before the walk, and before the viewer asks for a terminal.
pub fn run(args: &ScanArgs, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    let save_in = args.save.then(|| super::needed(index_dir)).transpose()?;
    if args.interactive {
        return super::view::scan(args, index_dir, save_in, output);
    }
    super::query::scan(args, index_dir, save_in, output)
}

impl Scanned {
    /// The scan as the queries read it.
    pub fn view(&self) -> ArenaView<'_> {
        let root = std::path::absolute(&self.root).unwrap_or_else(|_| self.root.clone());
        ArenaView::new(&self.arena, &self.rollup, root)
    }
}

/// The size the rows are ranked and shown by.
pub fn size_kind(args: &WalkArgs) -> SizeKind {
    if args.apparent_size || args.size == Some(crate::cli::SizeKind::Apparent) {
        SizeKind::Apparent
    } else {
        SizeKind::Allocated
    }
}

/// The scan block: the root, the scan's options, times and totals, the
/// volumes it met, and the directories the excludes kept it out of, the
/// first `listed` of them when set (a list verb's).
pub fn scan_block(
    scanned: &Scanned,
    walk_args: &WalkArgs,
    size: SizeKind,
    listed: Option<usize>,
) -> ScanBlock {
    let arena = &scanned.arena;
    let summary = &scanned.summary;
    let view = scanned.view();
    let root = view.node(0);
    let (excluded, excluded_unlisted) = excluded(arena, view.root_path(), listed);
    ScanBlock {
        id: None,
        root: view.root_path().to_string_lossy().into_owned(),
        root_as_given: scanned.root_as_given.to_string_lossy().into_owned(),
        started_at: iso8601(scanned.started_ns),
        finished_at: iso8601(scanned.finished_ns),
        size_kind: size.as_str(),
        attrs: match walk_args.attrs {
            AttrsArg::Basic => "basic",
            AttrsArg::Full => "full",
        },
        thread_count: summary.threads as u64,
        fs_type: root_volume(arena, view.root_path()).map(|v| v.fs_type.clone()),
        device_confined: walk_args.one_file_system,
        total_allocated_bytes: root.allocated,
        total_apparent_bytes: root.apparent,
        file_count: root.file_count,
        dir_count: root.dir_count,
        error_count: summary.unreadable_dirs + summary.entry_errors,
        vanished_count: arena.vanished(),
        incremental: scanned.incremental.is_some(),
        parent_scan_id: scanned.parent.as_ref().map(ToString::to_string),
        rescanned_dirs: scanned.incremental,
        volatile_count: scanned.volatile,
        fallback_reason: scanned.fallback,
        volumes: arena
            .volumes()
            .iter()
            .map(|v| VolumeEntry {
                mount_point: v.mount_point.to_string_lossy().into_owned(),
                fs_type: v.fs_type.clone(),
                entered: v.entered(),
                reason: v.reason.map(Skip::as_str),
                read_only: v.read_only,
                total_bytes: v.total_bytes,
                free_bytes: v.free_bytes,
                atime_updates: v.atime_updates.map(AtimeUpdates::as_str),
                used_bytes: v.used_bytes,
                dev: v.dev,
                options: v.options.clone(),
            })
            .collect(),
        excluded_count: summary.excluded,
        excluded,
        excluded_unlisted,
    }
}

/// The volume the scan's root, `root`, lies on, of the volumes the walk
/// met ([`holds_root`]). `None` where the walk could not read it, which it
/// logs: a volume it met below the root is another filesystem, entered or
/// not, and names nothing of the root's.
pub fn root_volume<'a>(arena: &'a Arena, root: &Path) -> Option<&'a duscope_walk::VolumeInfo> {
    let (dev, _) = arena.root_volume();
    arena
        .volumes()
        .iter()
        .find(|v| holds_root(v.dev, &v.mount_point, dev, root))
}

/// Whether the volume on device `dev` mounted at `mount` is the one a root
/// at `root`, on device `root_dev`, lies on: the root's device, mounted at
/// the root or anywhere but below it (above it, or, for macOS's Data
/// volume, at `/System/Volumes/Data` for a root reached through a
/// firmlink). One mounted below the root is a mount the walk met there,
/// though it shares the root's device (a bind mount of its filesystem).
pub fn holds_root(dev: u64, mount: &Path, root_dev: u64, root: &Path) -> bool {
    dev == root_dev && (mount == root || !mount.starts_with(root))
}

/// The directories the excludes kept the scan out of, path bytewise: the
/// first `listed` in the scan's order when set, as a saved scan's ids order
/// them (pre-order, siblings bytewise), and how many that leaves out.
fn excluded(arena: &Arena, root: &Path, listed: Option<usize>) -> (Vec<ExcludedEntry>, u64) {
    let skipped: Vec<(DirId, &'static str)> = arena
        .skipped()
        .iter()
        .filter(|(_, reason)| {
            matches!(
                reason,
                Skip::Excluded | Skip::ExcludedCache | Skip::Containers
            )
        })
        .map(|(&dir, reason)| (dir, reason.as_str()))
        .collect();
    if skipped.is_empty() {
        return (Vec::new(), 0);
    }
    // Each directory's name and parent, to spell the paths.
    let dirs: HashMap<DirId, (&[u8], DirId)> = arena
        .entries()
        .filter_map(|view| view.dir.map(|dir| (dir, (view.name, view.parent))))
        .collect();
    // Each directory's names below the root, outermost first: compared as
    // lists, they order the directories as the index numbers them.
    let names_of = |dir: DirId| {
        let mut names = Vec::new();
        let mut at = dir;
        while at != DirId::ROOT {
            let (name, parent) = dirs[&at];
            names.push(name);
            at = parent;
        }
        names.reverse();
        names
    };
    let path_of = |names: &[&[u8]]| {
        let mut path = root.as_os_str().as_bytes().to_vec();
        for name in names {
            if path.last() != Some(&b'/') {
                path.push(b'/');
            }
            path.extend_from_slice(name);
        }
        path
    };
    let mut ordered: Vec<(Vec<&[u8]>, &'static str)> = skipped
        .into_iter()
        .map(|(dir, reason)| (names_of(dir), reason))
        .collect();
    ordered.sort();
    let shown = listed.map_or(ordered.len(), |cap| cap.min(ordered.len()));
    let unlisted = (ordered.len() - shown) as u64;
    let mut rows: Vec<(Vec<u8>, &'static str)> = ordered[..shown]
        .iter()
        .map(|(names, reason)| (path_of(names), *reason))
        .collect();
    rows.sort();
    let rows = rows
        .into_iter()
        .map(|(path, reason)| ExcludedEntry {
            path: String::from_utf8_lossy(&path).into_owned(),
            reason,
        })
        .collect();
    (rows, unlisted)
}

/// The id `scanned` will have saved under `dir`, chosen before its output is
/// written so the output can carry it. It comes from the root's path, the
/// scan's start and a salt ([`salt`]), so even under the test clock, where
/// no byte of it is random, it differs between two checkouts.
pub fn scan_id(scanned: &Scanned, dir: &Path) -> Result<ScanId, Failure> {
    let root = scanned.root.as_os_str().as_bytes();
    let salt = salt(dir, root, scanned.started_ns).map_err(|e| {
        Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot read random bytes for the scan id: {e}"),
        )
    })?;
    Ok(ScanId::new(root, scanned.started_ns, salt))
}

/// `--save`: the scan's index, written under the index directory once the
/// output is out, then, when `announce`, its id on stderr for people (the
/// envelope carries it already). A failure is `index_write_failed` (exit 1),
/// or `untrusted_index` for an index directory whose `scans` is a symbolic
/// link, [reported](Failure::reported), which `main` writes on stderr alone:
/// the output already written stands.
pub fn save(
    scanned: &Scanned,
    walk: &WalkArgs,
    excludes: &[String],
    id: &ScanId,
    dir: &Path,
    output: &Output,
    announce: bool,
) -> Result<(), Failure> {
    save_under(scanned, walk, excludes, id, dir, output, announce).map(drop)
}

/// [`save`], returning the id the scan is saved under: `id`, or a fresh one
/// where `id` names a saved scan by the time of the save, which is never
/// replaced. What a caller that reads the saved scan back opens.
pub fn save_under(
    scanned: &Scanned,
    walk: &WalkArgs,
    excludes: &[String],
    id: &ScanId,
    dir: &Path,
    output: &Output,
    announce: bool,
) -> Result<ScanId, Failure> {
    // Ctrl-C, or a tool call's cancellation, stays unreported: `main` then
    // replaces a tool's envelope, whose scan id names no file (P3-MCP-09).
    let saved = write_index(scanned, walk, excludes, id, dir).map_err(|failure| {
        if save_refused(&failure) {
            failure.reported()
        } else {
            failure
        }
    })?;
    // An MCP tool's scan is the server's to remove; a person's never is.
    if super::mcp::running_call().is_some() {
        super::scans::mark_served(dir, &saved);
    }
    // The id the output gave named a saved scan by the time of the save,
    // which is never replaced: the scan is saved under a fresh id, and
    // stderr says so whatever the mode.
    if saved != *id {
        log::warn!(
            "scan id {id}, which the output gives, names another saved scan by now: this scan \
             is saved as {saved} ({})",
            index_path(dir, &saved).display()
        );
    } else if announce && !output.is_json() {
        crate::out::stderr_line(&format!(
            "saved as {id} ({})",
            index_path(dir, id).display()
        ));
    }
    Ok(saved)
}

/// Whether `failure` is a save that failed, `index_write_failed`, or that
/// was refused, `untrusted_index` for a linked `scans`: either comes after
/// the output.
fn save_refused(failure: &Failure) -> bool {
    matches!(failure.code, "index_write_failed" | "untrusted_index")
}

/// What a failed save says: `index_write_failed`, and how to get past it
/// after `scan --save` (`rescan` and `import` give their own,
/// [`save_hint`]).
fn save_failed(message: String) -> Failure {
    Failure::new(Exit::Runtime, "index_write_failed", message)
        .hint("Run duscope scan --save again with --index-dir naming a writable directory")
}

/// [`save`]'s `failure` for a verb other than `scan --save`: a failed save
/// gets `hint`, which runs that verb again; any other failure (Ctrl-C) stays
/// as it is.
pub(super) fn save_hint(failure: Failure, hint: impl Into<String>) -> Failure {
    if failure.code == "index_write_failed" {
        failure.hint(hint)
    } else {
        failure
    }
}

/// Writes the index of `scanned` under `dir`, silently: what `save` and a
/// verb that reads a scan it ran as an index file share. Stopped by the
/// scan's flag ([`Scanned::stop`]), or a tool call's save by a stop of the
/// call before the file has its name, it fails `interrupted` (exit 130) and
/// saves nothing. Returns the id the scan is saved under: `id`, or a fresh
/// one where `id` names a saved scan by then, which is never replaced.
///
/// The save first removes the temporary files of writes that will not
/// finish ([`super::scans::sweep_temporaries`]). From before its own
/// temporary file is made to its rename, SIGINT, SIGTERM and SIGHUP set the
/// flag the write polls, the scan's or the tool call's, through the walk's
/// watcher ([`duscope_walk::watch_save`]), so the write stops and removes
/// its file; the signal is kept ([`ending`]). From a shell the process then
/// ends as `main` ends an interrupted command, and by the signal itself for
/// SIGTERM and SIGHUP ([`report_interrupt`]); a SIGTERM or SIGHUP that came
/// once the file had its name ends it too. Under MCP the call is answered,
/// then the server ends ([`super::mcp`]).
pub(super) fn write_index(
    scanned: &Scanned,
    walk: &WalkArgs,
    excludes: &[String],
    id: &ScanId,
    dir: &Path,
) -> Result<ScanId, Failure> {
    write_index_with(scanned, walk, excludes, id, dir, true)
}

/// [`write_index`] for a rescan the viewer runs beside its terminal, which
/// arms no signal: SIGTERM and SIGHUP are the viewer's, which puts the
/// terminal back before the process ends.
pub(super) fn write_index_in_viewer(
    scanned: &Scanned,
    walk: &WalkArgs,
    excludes: &[String],
    id: &ScanId,
    dir: &Path,
) -> Result<ScanId, Failure> {
    write_index_with(scanned, walk, excludes, id, dir, false)
}

/// The signal that stopped this process's save, or came while it was armed
/// ([`write_index`]), for the process to end by.
static ENDED: Mutex<Option<duscope_walk::Ending>> = Mutex::new(None);

/// The signal [`ENDED`] keeps, if any.
pub(super) fn ending() -> Option<duscope_walk::Ending> {
    *ENDED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The signal [`ENDED`] keeps, taken: a server takes it once its call's
/// verb has returned.
pub(super) fn take_ending() -> Option<duscope_walk::Ending> {
    ENDED.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// [`write_index`], with SIGINT, SIGTERM and SIGHUP armed over the write
/// when `armed`.
fn write_index_with(
    scanned: &Scanned,
    walk: &WalkArgs,
    excludes: &[String],
    id: &ScanId,
    dir: &Path,
    armed: bool,
) -> Result<ScanId, Failure> {
    super::scans::sweep_temporaries(dir);
    let root_volume = root_volume(&scanned.arena, &scanned.root);
    // The test clock stands still, so a scan timed on it is recorded after
    // the ones saved at that instant before it. A time that is given is
    // kept: --test-now's, and an import's.
    let later = if scanned.source == "scan" && walk.test_now.is_none() {
        test_turn(dir, scanned.started_ns)
    } else {
        0
    };
    let meta = ScanMeta {
        scan_id: id.clone(),
        root: scanned.root.as_os_str().as_bytes().to_vec(),
        root_as_given: scanned.root_as_given.as_os_str().as_bytes().to_vec(),
        started_at: scanned.started_ns + later,
        finished_at: scanned.finished_ns + later,
        options: written_options(walk, excludes, &scanned.baseline),
        platform: duscope_walk::system(),
        scanning_uid: duscope_walk::effective_uid(),
        thread_count: scanned.summary.threads as u64,
        size_kind: size_kind(walk).as_str(),
        volume_total: root_volume.map_or(0, |v| v.total_bytes),
        volume_free: root_volume.map_or(0, |v| v.free_bytes),
        unaccounted_bytes: unaccounted(scanned),
        error_count: scanned.summary.unreadable_dirs + scanned.summary.entry_errors,
        vanished_count: scanned.arena.vanished(),
        excluded_count: scanned.summary.excluded,
        clones_unavailable: scanned.summary.clones_unavailable,
        incremental: scanned.incremental.is_some(),
        parent_scan_id: scanned.parent.as_ref().map(ToString::to_string),
        source: scanned.source.to_owned(),
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let started = Instant::now();
    let write = |stop: &Arc<AtomicBool>| {
        // Armed on the flag the write polls, whichever it is.
        let watch = armed
            .then(|| duscope_walk::watch_save(stop).ok().flatten())
            .flatten();
        let written = IndexWriter::write_until(&scanned.arena, &scanned.rollup, &meta, dir, stop);
        if let Some(ending) = watch.and_then(duscope_walk::SaveWatch::stand_down) {
            ENDED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert(ending);
        }
        written
    };
    // A tool call's save is the call's point of no return, claimed as the
    // file takes its name: a cancellation or a deadline that comes after
    // that is ignored, and the call is answered with what its verb did; one
    // that comes before stops the save, which then saves nothing.
    let saved = match super::mcp::running_call() {
        Some(call) => call.commit_with(write),
        None => write(&scanned.stop),
    }
    .map_err(|e| match e {
        // Ctrl-C, or the tool call's cancellation or deadline, after the
        // walk or an import's read: one line on stderr from a shell, as
        // during the walk.
        CoreError::IndexWriteStopped => Failure::new(
            Exit::Interrupted,
            "interrupted",
            "the scan was interrupted before its index was saved",
        ),
        // Refused before anything is written: the location rule's code.
        e @ CoreError::LinkedScans(_) => super::source::core_failure(e),
        e => save_failed(e.to_string()),
    })?;
    // A SIGTERM or SIGHUP after the write's last look, the file named: from
    // a shell the process still ends by it, through `main`, which drops a
    // scratch directory first. A Ctrl-C there is a Ctrl-C after the save,
    // which ends nothing, as before. Under MCP the server ends once the call
    // is answered with what its verb did.
    if super::mcp::running_call().is_none()
        && let Some(ending @ (duscope_walk::Ending::Terminate | duscope_walk::Ending::HangUp)) =
            ending()
    {
        log::info!("the scan is saved as {saved}, and the process was asked to end ({ending:?})");
        return Err(Failure::new(
            Exit::Interrupted,
            "interrupted",
            format!("the scan was saved as {saved}, and the process was asked to end"),
        ));
    }
    let secs = started.elapsed().as_secs_f64();
    let entries = scanned.rollup.len();
    #[allow(clippy::cast_precision_loss)]
    let per_entry = secs * 1e6 / entries.max(1) as f64;
    log::info!(
        "write: {} entries in {secs:.3} s: {per_entry:.2} µs/entry",
        thousands(entries as u64)
    );
    Ok(saved)
}

/// The scan's options as `scan_meta.options` records them, for a rescan
/// and for telling which saved scans hold the tree a scan would: `excludes`
/// holds `--exclude`'s patterns and the configuration's, `exclude_files`
/// and `ignore_files` the files `--exclude-from` and `--ignore-from` named
/// (absolute, so that a rescan from elsewhere reads them), `caches_extra`
/// the configuration's cache rules under `--exclude-caches`, each with its
/// bytes beside it where they are not UTF-8 (`exclude_files_raw`,
/// `ignore_files_raw`, `caches_extra_raw`); and, where an
/// exclude pattern ending in `/` may lie, [`EXCLUDE_DIALECT`]. A save
/// writes them with what the next rescan checks the scan against
/// ([`written_options`]).
pub(super) fn saved_options(walk: &WalkArgs, excludes: &[String]) -> String {
    let options = scan_options(walk, excludes);
    if !may_leave_out_dirs_only(&options) {
        return options.to_json();
    }
    marked(&options, &Baseline::default())
}

/// `scan_meta.options` as a save writes it: [`saved_options`], and beside
/// them `baseline`, what the next incremental rescan checks the scan
/// against.
fn written_options(walk: &WalkArgs, excludes: &[String], baseline: &Baseline) -> String {
    let options = scan_options(walk, excludes);
    if !may_leave_out_dirs_only(&options) {
        return options.to_json_with(baseline);
    }
    marked(&options, baseline)
}

/// `options`, the dialect they were read in and `baseline`, in one object.
fn marked(options: &ScanOptions, baseline: &Baseline) -> String {
    #[derive(serde::Serialize)]
    struct Marked<'a> {
        #[serde(flatten)]
        options: &'a ScanOptions,
        exclude_dialect: &'static str,
        #[serde(flatten)]
        baseline: &'a Baseline,
    }
    let marked = Marked {
        options,
        exclude_dialect: EXCLUDE_DIALECT.1,
        baseline,
    };
    serde_json::to_string(&marked).unwrap_or_default()
}

/// The key, and its value, that a scan's saved options hold when an
/// exclude pattern ending in `/` may lie among them, which the scan read as
/// a glob that leaves out directories only ([`exclude_pattern`]). Earlier
/// builds of duscope read such a pattern as a gitignore line, which could
/// leave out something else (`{build,dist}/` left out neither), and saved
/// no such key: a scan saved by one holds the same options but not the
/// same tree, so a scan run now never takes it for its own, and a rescan
/// reads its tree whole ([`excludes_read_otherwise`]). The options of any
/// other scan are saved as an earlier build saved them, and either answers
/// for the other.
pub(super) const EXCLUDE_DIALECT: (&str, &str) = ("exclude_dialect", "glob");

/// Whether an exclude pattern ending in `/` may lie among `options`: one of
/// its patterns ends so, or it names an `--exclude-from` file, whose lines
/// the options do not hold.
fn may_leave_out_dirs_only(options: &ScanOptions) -> bool {
    options
        .excludes
        .iter()
        .any(|pattern| pattern.ends_with('/'))
        || !options.exclude_files.is_empty()
}

/// Whether the scan whose saved options are `options`, as `saved` (the
/// JSON its `scan_meta.options` holds) writes them, may have read an
/// exclude pattern ending in `/` otherwise than a scan with those options
/// reads it now: such a pattern may lie among them, and they lack
/// [`EXCLUDE_DIALECT`] or hold another value for it.
pub(super) fn excludes_read_otherwise(options: &ScanOptions, saved: &str) -> bool {
    let (key, glob) = EXCLUDE_DIALECT;
    let value: serde_json::Value = serde_json::from_str(saved).unwrap_or_default();
    may_leave_out_dirs_only(options)
        && value.get(key).and_then(serde_json::Value::as_str) != Some(glob)
}

/// The files of patterns `walk` names (`--exclude-from`, `--ignore-from`,
/// and the configuration's `[caches] extra` under `--exclude-caches`), as
/// named: a verb reads the working directory before it reads its scans or
/// scans ([`super::working_dir_for`]) where one of them is relative.
pub(super) fn named_files(walk: &WalkArgs) -> impl Iterator<Item = &Path> {
    walk.exclude_from
        .iter()
        .chain(&walk.ignore_from)
        .chain(walk.caches_extra.iter().filter(|_| walk.exclude_caches))
        .map(PathBuf::as_path)
}

/// [`saved_options`], as the options themselves.
pub(super) fn scan_options(walk: &WalkArgs, excludes: &[String]) -> ScanOptions {
    // Each file joined here is absolute, or the verb read the working
    // directory where one is relative ([`named_files`]) before it got here:
    // the empty path of one gone stands for no file.
    let cwd = std::env::current_dir().unwrap_or_default();
    // Each path as UTF-8, and its bytes beside it where they are not, so
    // that a rescan reads the file the scan read.
    let absolute = |files: &[PathBuf]| {
        rescan::paths_text(&files.iter().map(|file| cwd.join(file)).collect::<Vec<_>>())
    };
    let (exclude_files, exclude_files_raw) = absolute(&walk.exclude_from);
    let (ignore_files, ignore_files_raw) = absolute(&walk.ignore_from);
    let (caches_extra, caches_extra_raw) = walk
        .caches_extra
        .as_ref()
        .filter(|_| walk.exclude_caches)
        .map(|file| rescan::path_text(&cwd.join(file)))
        .unzip();
    ScanOptions {
        clones: !walk.no_clones,
        one_file_system: walk.one_file_system,
        include_network: walk.include_network,
        follow_symlinks: walk.follow_symlinks,
        excludes: excludes
            .iter()
            .chain(&walk.config_excludes)
            .cloned()
            .collect(),
        exclude_files,
        exclude_files_raw,
        ignore_files,
        ignore_files_raw,
        exclude_caches: walk.exclude_caches,
        caches_extra,
        caches_extra_raw: caches_extra_raw.flatten(),
        skip_containers: walk.skip_containers,
        threads: walk.threads.unwrap_or(0),
        size_kind: size_kind(walk).as_str().to_owned(),
    }
}

/// The scan's warnings, of a scan that is not saved ([`warnings_saved`]):
/// the tests' shorthand.
#[cfg(test)]
pub fn warnings(scanned: &Scanned) -> Vec<Warning> {
    warnings_saved(scanned, None)
}

/// The scan's warnings; `saved` names the saved scan it is, or is saved as
/// once the output is out (`scan --save`, `rescan`): its id and index file.
/// Where a warning's hint names the command that takes the scan again, a
/// saved scan's is a rescan of it, another's a scan saved ([`Retake`]).
pub fn warnings_saved(scanned: &Scanned, saved: Option<(&str, &Path)>) -> Vec<Warning> {
    let summary = &scanned.summary;
    let view = scanned.view();
    let retake = || Retake::of(&scanned.root, saved.filter(|_| scanned.source == "scan"));
    let partial = PartialRead {
        dirs: summary.unreadable_dirs,
        entries: summary.entry_errors,
        protected: None,
    }
    .over(&view, retake);
    let mut warnings = quality_warnings(
        partial,
        Mounts {
            volumes: summary.mounts_excluded,
            automount_points: view.automount_points(0),
        },
        scanned.arena.vanished(),
    );
    warnings.extend(clones_unavailable(
        scanned.clones_asked && summary.clones_unavailable,
    ));
    warnings.extend(upper_bound(view.node(0).upper_bound));
    warnings.extend(dataless_present(view.dataless(0)));
    if scanned.full_disk_access_missing {
        warnings.push(full_disk_access_missing(&retake()));
    }
    warnings
}

/// `dataless_present`, when cloud placeholders (iCloud, Dropbox, `OneDrive`)
/// lie under the path: their logical size counts in apparent sizes, but
/// their content is not on this disk, so deleting them frees nothing here.
pub fn dataless_present(dataless: Dataless) -> Option<Warning> {
    (dataless.files > 0).then(|| Warning {
        code: "dataless_present",
        message: format!(
            "{} files are cloud placeholders (iCloud, Dropbox, OneDrive) whose content is not \
             on this disk: {} bytes of apparent size that deleting them would not free here",
            thousands(dataless.files),
            thousands(dataless.apparent)
        ),
        count: Some(dataless.files),
        hint: Some("Run duscope summary to see their logical size as dataless_bytes".to_owned()),
    })
}

/// `full_disk_access_missing`: macOS's privacy protections refused the
/// probe's folders, so a scan of the home misses what they protect. The
/// grant belongs to the app that started duscope (the terminal), or, over
/// MCP, to the app that runs the server, which the warning names when the
/// process's ancestors tell it. Its hint names the command that takes the
/// scan again once the grant is made (`retake`).
pub fn full_disk_access_missing(retake: &Retake) -> Warning {
    let (holder, _) = host_app();
    Warning {
        code: "full_disk_access_missing",
        message: format!(
            "{holder} has no Full Disk Access: macOS refused to open ~/Library/Mail and \
             ~/Library/Safari, so the folders it protects are left out of the totals"
        ),
        count: None,
        hint: Some(full_disk_access_hint(retake)),
    }
}

/// The app whose Full Disk Access a scan has, as a warning names it (the
/// holder, with what it is) and as its hint asks for the grant (the
/// grantee): the app that started duscope (the terminal), or, over MCP,
/// the app that runs the server.
fn host_app() -> (String, String) {
    let mcp = SERVING_MCP.load(Ordering::Relaxed);
    match (duscope_walk::host_app(), mcp) {
        (Some(app), true) => (format!("{app}, the app running this MCP server,"), app),
        (Some(app), false) => (format!("{app}, the app running duscope,"), app),
        (None, true) => (
            "the app running this MCP server".to_owned(),
            "the app that starts duscope mcp".to_owned(),
        ),
        (None, false) => (
            "the terminal running duscope".to_owned(),
            "your terminal app".to_owned(),
        ),
    }
}

/// The Full Disk Access hint: grant it, then take the scan again so that
/// the next read takes the new scan (`retake`). Over MCP, `duscope_scan`
/// saves the scan it runs, which the next tool call reads.
fn full_disk_access_hint(retake: &Retake) -> String {
    let (_, grantee) = host_app();
    let rerun = if SERVING_MCP.load(Ordering::Relaxed) {
        "restart it, and call duscope_scan again".to_owned()
    } else {
        format!("then run {}", retake.command())
    };
    format!(
        "Grant {grantee} Full Disk Access in System Settings > Privacy & Security > Full Disk \
         Access, {rerun}"
    )
}

/// The command a hint names to take a scan again once what kept it from
/// reading is fixed, so that the next read of the path takes the new scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retake {
    /// A saved scan of `root`, the one `id` names in the index file `file`:
    /// `duscope rescan --full --scan <id> <root>`, which takes that scan
    /// again with its options, into its index directory, named as every
    /// hint names a saved scan ([`super::next::command`]: `--index-dir`
    /// where a command without it would not find the scan). A whole read: a
    /// rescan that reads only what changed takes from the saved scan each
    /// folder whose times have not moved, and a grant of access moves none.
    Rescan {
        /// The scan's root.
        root: PathBuf,
        /// Its id.
        id: String,
        /// Its index file.
        file: PathBuf,
    },
    /// A scan of the root not saved, or a tree `import` read, which no
    /// rescan takes again: `duscope scan --save <root>`, which a later read
    /// takes over any older saved scan of it.
    Save(PathBuf),
}

impl Retake {
    /// How a scan of `root` is taken again: a rescan of the saved scan
    /// `saved` names (its id and index file), else a scan saved.
    pub fn of(root: &Path, saved: Option<(&str, &Path)>) -> Retake {
        match saved {
            Some((id, file)) => Retake::Rescan {
                root: root.to_owned(),
                id: id.to_owned(),
                file: file.to_owned(),
            },
            None => Retake::Save(root.to_owned()),
        }
    }

    /// The command, its words quoted for a shell.
    fn command(&self) -> String {
        match self {
            Retake::Rescan { root, id, file } => format!(
                "{} {}",
                super::next::command("rescan", None, &["--full"], id, file),
                shell_quote(&root.to_string_lossy())
            ),
            Retake::Save(root) => format!(
                "duscope scan --save {}",
                shell_quote(&root.to_string_lossy())
            ),
        }
    }
}

/// What a scan could not read under the path read, for `partial_read` and
/// `--strict`: the directories it could not read, and the entries the
/// directories it read listed but it could not examine (a mode that lets a
/// folder be listed but not searched, an `ELOOP`, an `EIO`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartialRead {
    /// The directories it could not read.
    pub dirs: u64,
    /// The entries it could not examine.
    pub entries: u64,
    /// Where one of the directories is a folder of the home that macOS's
    /// privacy protections keep from a process without Full Disk Access
    /// ([`PartialRead::over`]): how the scan is taken again once the grant
    /// is made, which `partial_read`'s hint then names.
    pub protected: Option<Retake>,
}

/// Directories alone, of a caller that counts no entries.
impl From<u64> for PartialRead {
    fn from(dirs: u64) -> PartialRead {
        PartialRead {
            dirs,
            ..PartialRead::default()
        }
    }
}

impl PartialRead {
    /// Everything the scan could not read, directories and entries.
    pub fn count(&self) -> u64 {
        self.dirs.saturating_add(self.entries)
    }

    /// What the scan could not read, each kind with a count named: the
    /// directories alone, the entries alone, or both.
    pub fn said(&self) -> String {
        let dirs = format!("{} directories could not be read", thousands(self.dirs));
        let entries = format!("{} entries could not be examined", thousands(self.entries));
        match (self.dirs, self.entries) {
            (_, 0) => dirs,
            (0, _) => entries,
            _ => format!("{dirs} and {entries}"),
        }
    }

    /// With [`PartialRead::protected`] set, to `retake`, where a folder the
    /// privacy protections keep ([`duscope_walk::privacy_protected_below`])
    /// lies under the path `view` reads and could not be read. Each is found
    /// from the path down by its subdirectories' names, only where a
    /// directory could not be read.
    #[must_use]
    pub fn over(mut self, view: &dyn TreeView, retake: impl FnOnce() -> Retake) -> PartialRead {
        if self.dirs > 0
            && protected_below(view.root_path())
                .iter()
                .any(|rel| unread_at(view, rel))
        {
            self.protected = Some(retake());
        }
        self
    }
}

/// The folders of the home that macOS's privacy protections keep from a
/// process without Full Disk Access that lie below `root`, each relative to
/// it, by either path the walk knows for it; the home resolved as the probe
/// resolves it.
fn protected_below(root: &Path) -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
        return Vec::new();
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    duscope_walk::privacy_protected_below(root, &resolve_path(&cwd, Path::new(&home)).real)
}

/// Whether the directory at `rel`, relative to the path `view` reads, is in
/// the scan and could not be read.
fn unread_at(view: &dyn TreeView, rel: &Path) -> bool {
    let mut at = 0;
    for part in rel.components() {
        let std::path::Component::Normal(name) = part else {
            return false;
        };
        let child = view
            .child_dirs(at)
            .into_iter()
            .map(|(id, _)| id)
            .find(|&id| *view.name(id) == *name.as_bytes());
        match child {
            Some(id) => at = id,
            None => return false,
        }
    }
    view.node(at).unreadable
}

/// `clones_unavailable`, when `--clones` was asked of a filesystem without
/// clone ids.
pub fn clones_unavailable(unavailable: bool) -> Option<Warning> {
    unavailable.then(|| Warning {
        code: "clones_unavailable",
        message: "--clones was asked of a filesystem without clone ids; its clones count \
                  in full, as du counts them"
            .to_owned(),
        count: None,
        hint: Some(
            "Only APFS reports clone ids; rerun duscope without --clones elsewhere".to_owned(),
        ),
    })
}

/// `partial_read`'s hint, unless a folder the privacy protections keep is
/// among those unread ([`PartialRead::protected`]). A list verb, which
/// takes `--strict`, also offers it ([`offer_strict`]).
const PARTIAL_READ_HINT: &str = "Rerun duscope as a user who can read them";

/// What a scan did not enter for a mount's reason, for `mounts_excluded`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Mounts {
    /// The volumes it met and did not enter, which `scan.volumes` names.
    pub volumes: u64,
    /// The automount points the kernel had not mounted, which have no
    /// volume of their own and carry the flag `automount`.
    pub automount_points: u64,
}

/// What a scan says of its own totals, in a fresh scan or a saved one:
/// what it could not read (`partial`), mounts it did not enter, and entries
/// that vanished while it read them, each counted under the path read.
pub fn quality_warnings(
    partial: impl Into<PartialRead>,
    mounts: Mounts,
    vanished: u64,
) -> Vec<Warning> {
    let partial = partial.into();
    let mut warnings = Vec::new();
    if partial.count() > 0 {
        warnings.push(Warning {
            code: "partial_read",
            message: format!("{}; the totals are a lower bound", partial.said()),
            count: Some(partial.count()),
            hint: Some(
                partial
                    .protected
                    .as_ref()
                    .map_or_else(|| PARTIAL_READ_HINT.to_owned(), full_disk_access_hint),
            ),
        });
    }
    let mounts_excluded = mounts.volumes + mounts.automount_points;
    if mounts_excluded > 0 {
        let volumes = format!(
            "{} mounted filesystems were not entered (scan.volumes says why)",
            thousands(mounts.volumes)
        );
        let points = format!(
            "{} automount points the kernel had not mounted (each flagged automount)",
            thousands(mounts.automount_points)
        );
        let message = match (mounts.volumes, mounts.automount_points) {
            (_, 0) => volumes,
            (0, _) => format!("{points} were not entered"),
            _ => format!("{volumes}, nor {points}"),
        };
        warnings.push(Warning {
            code: "mounts_excluded",
            message,
            count: Some(mounts_excluded),
            hint: Some(
                "Rerun duscope scan with --include-network, or without -x, to enter them"
                    .to_owned(),
            ),
        });
    }
    if vanished > 0 {
        warnings.push(Warning {
            code: "vanished",
            message: format!(
                "{} entries disappeared while the scan read them",
                thousands(vanished)
            ),
            count: Some(vanished),
            hint: Some("Rerun duscope scan once the tree is quiet".to_owned()),
        });
    }
    warnings
}

/// The warnings of a list verb (`top`, `tree`, `by-type`, `stale`,
/// `caches`), the verbs that take `--strict`: `partial_read`'s hint offers
/// it too, unless it is the Full Disk Access one.
pub fn offer_strict(warnings: &mut [Warning]) {
    for warning in warnings
        .iter_mut()
        .filter(|w| w.code == "partial_read" && w.hint.as_deref() == Some(PARTIAL_READ_HINT))
    {
        warning.hint = Some(format!(
            "{PARTIAL_READ_HINT}, or with --strict to fail instead"
        ));
    }
}

/// `upper_bound`, when the root's totals may count shared blocks more than
/// once.
pub fn upper_bound(upper_bound: bool) -> Option<Warning> {
    upper_bound.then(|| Warning {
        code: "upper_bound",
        message: "some files may share blocks with others; the totals are an upper bound"
            .to_owned(),
        count: None,
        hint: None,
    })
}

/// The one line for people: the root's total, counts, and time, and the
/// threads a walk ran (an import ran none).
pub fn footer(scan: &ScanBlock, scanned: &Scanned, output: &Output) -> String {
    let total = if scan.size_kind == "apparent" {
        scan.total_apparent_bytes
    } else {
        scan.total_allocated_bytes
    };
    let threads = if scan.thread_count > 0 {
        format!(", {} threads", scan.thread_count)
    } else {
        String::new()
    };
    format!(
        "{} {} · {} files · {} dirs · {:.1} s{threads}",
        output.units.size(total),
        scan.size_kind,
        thousands(scan.file_count),
        thousands(scan.dir_count),
        scanned.elapsed.as_secs_f64(),
    )
}

/// Now, Unix nanoseconds: `--test-now` when given, else [`clock::now`]
/// (which honours `DUSCOPE_TEST_NOW` in a debug build). The scan is timed
/// on it and the queries measure ages and the scan's own age on it, so both
/// read one clock.
pub fn now(walk_args: &WalkArgs) -> Result<i64, Failure> {
    match &walk_args.test_now {
        Some(text) => timegrammar::parse_date(text)
            .map(|date| date.ns)
            .map_err(|e| Failure::new(Exit::Usage, "usage", format!("--test-now {e}"))),
        None => Ok(clock::now()),
    }
}

/// Scans the tree `walk_args` names, for a command that reads its files of
/// patterns nowhere else ([`PatternFiles`]).
pub fn scan(walk_args: &WalkArgs, excludes: &[String]) -> Result<Scanned, Failure> {
    scan_reading(walk_args, excludes, &PatternFiles::default())
}

/// [`scan`], taking the bytes of its files of patterns from `files`, the
/// command's.
pub fn scan_reading(
    walk_args: &WalkArgs,
    excludes: &[String],
    files: &PatternFiles,
) -> Result<Scanned, Failure> {
    let walked = |root: &Path, opts: &WalkOptions, sink: &mut dyn FnMut(ScanEvent)| {
        Ok::<_, Infallible>(walk(root, opts, sink))
    };
    let Ok(scanned) = scan_by(walk_args, excludes, files, walked)?;
    Ok(scanned)
}

/// The files of patterns one command's options name (`--exclude-from`,
/// `--ignore-from`, the configuration's `[caches] extra`), each read at
/// most once, by the path the options name it by: the argument as given,
/// joined to the working directory, which a command does not change, so a
/// file named by two flags, or by one twice, is read once. Every reader of
/// their bytes in the command takes them from here: each saved scan's check
/// of its digests ([`option_file_sha256`]), the scan run
/// ([`scan_reading`]), a rescan and the full scan it falls back to, the
/// viewer's cache rules ([`cache_rules_reading`]), and its question of
/// whether a folder may be scanned alone. On macOS `/dev/stdin` and
/// `/dev/fd/N` open as the descriptor itself, whose offset a read moves: a
/// second read would find the file empty. Made for one command, never kept
/// for the process: the viewer's `r` and each MCP tool call read the files
/// again.
#[derive(Default)]
pub struct PatternFiles {
    /// Each file read, by its absolute path: its bytes, or the read's
    /// refusal, as the first reader named the file's flag.
    read: RefCell<HashMap<PathBuf, Read>>,
}

/// One file's read, as [`PatternFiles`] keeps it for the command.
type Read = Rc<Result<Vec<u8>, Failure>>;

impl PatternFiles {
    /// The bytes of `file`, or why they could not be read: read with `read`
    /// the first time the command asks for them (a regular file of at most
    /// [`OPTION_FILE_CAP`] bytes, links followed, whoever reads it). A
    /// failed read is kept too: the part of a file past its cap that it
    /// took from a descriptor is gone.
    pub(super) fn bytes(
        &self,
        file: &Path,
        read: impl FnOnce() -> Result<Vec<u8>, Failure>,
    ) -> Read {
        // As [`scan_options`] joins them: absolute, or the working directory
        // read where one is relative.
        let at = std::env::current_dir().unwrap_or_default().join(file);
        if let Some(read) = self.read.borrow().get(&at) {
            return Rc::clone(read);
        }
        log::debug!("read the file of patterns {}", file.display());
        let bytes = Rc::new(read());
        self.read.borrow_mut().insert(at, Rc::clone(&bytes));
        bytes
    }

    /// The bytes of `file`, where the command read them; nothing is read.
    fn read_already(&self, file: &Path) -> Option<Vec<u8>> {
        // As [`PatternFiles::bytes`] keys them.
        let at = std::env::current_dir().unwrap_or_default().join(file);
        let read = self.read.borrow();
        read.get(&at)?.as_ref().as_ref().ok().cloned()
    }
}

/// What a scan's tree is read by: given the root, the walk's options and
/// the sink, the walk's outcome, or `Err` when it gave up on a reading
/// [`scan`] does not make (a rescan's incremental walk that falls back).
pub(super) trait ReadTree<E>:
    FnOnce(&Path, &WalkOptions, &mut dyn FnMut(ScanEvent)) -> Result<Result<WalkSummary, WalkError>, E>
{
}

impl<E, F> ReadTree<E> for F where
    F: FnOnce(
        &Path,
        &WalkOptions,
        &mut dyn FnMut(ScanEvent),
    ) -> Result<Result<WalkSummary, WalkError>, E>
{
}

/// Scans the tree `walk_args` names as [`scan_reading`] does, reading it
/// with `read`; `Err` inside when `read` gave up.
pub(super) fn scan_by<E>(
    walk_args: &WalkArgs,
    excludes: &[String],
    files: &PatternFiles,
    read: impl ReadTree<E>,
) -> Result<Result<Scanned, E>, Failure> {
    // The working directory, only where a path needs it: none given (the
    // tree is the working directory), a relative one, or a relative file of
    // patterns.
    let cwd = super::working_dir_for(
        std::iter::once(walk_args.path.as_deref().unwrap_or(Path::new(".")))
            .chain(named_files(walk_args)),
    )?;
    let given = walk_args.path.clone().unwrap_or_else(|| cwd.clone());
    let (root, held_root) = walk_root(&cwd, &given)?;
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    // Before the option files are read and before the walk samples the
    // history's event id: a file changed, or a directory on the path
    // renamed, after this, is one the next rescan sees. Each file's bytes
    // after its stamp, read once in the command, the patterns built from
    // them: one written again in the stamp's tick keeps it. Bytes a saved
    // scan's check read before the stamp were read after the stamp that
    // scan recorded, which matched the file's as stamped now.
    let named = scan_options(walk_args, excludes);
    let path_ctimes = duscope_walk::fsevents::path_ctimes(&root);
    let option_files = rescan::option_files(&named);
    let (mut opts, option_file_sha256) = options(
        walk_args,
        excludes,
        home.as_deref(),
        &named,
        files,
        read_flag_file,
    )?;
    let baseline = Baseline {
        // A scan reads the whole tree: --max-age counts from its own start.
        full_read_started_at: None,
        path_ctimes,
        option_files,
        option_file_sha256,
    };
    super::source::between_reads();
    opts.held_root = match held_root {
        Some(held) => Some(held),
        // `/`, bound by a tool call, which no link can stand in for.
        None if super::mcp::bound_roots().is_some() => None,
        None => hold_root(&root, &given)?,
    };
    // The probe of the home's protected folders, when the root holds them,
    // before the walk meets them.
    let full_disk_access_missing = home.as_deref().is_some_and(|home| {
        let home = resolve_path(&cwd, Path::new(home)).real;
        holds_protected_folders(&root, &home, &opts)
            && duscope_walk::full_disk_access_missing(&home)
    });
    // The walk's setup, before the process's first scan, arming below,
    // starts its one Ctrl-C watcher thread.
    duscope_walk::prepare();
    // Ctrl-C stops the walk; if it has not stopped soon after, the process
    // ends anyway. Nothing is written before a scan completes, and once the
    // walk is over the output is written whole; Ctrl-C then sets the flag
    // alone, which stops the index write that follows (`write_index`). A
    // scan an MCP tool call runs stops instead when the call is cancelled or
    // runs past its deadline, which set the call's flag, during the walk or
    // the write, and leaves Ctrl-C to end the server as it would at any
    // other time; it counts its entries for the call's progress.
    let call = super::mcp::running_call();
    let interrupts = match &call {
        Some(call) => Interrupts::unarmed(Arc::clone(&call.cancel)),
        None => Interrupts::arm(),
    };
    opts.cancel = Arc::clone(&interrupts.flag);
    let stop = Arc::clone(&interrupts.flag);
    let started = Instant::now();
    let started_ns = now(walk_args)?;
    let mut arena = Arena::new(opts.attrs);
    let mut push_error = None;
    let mut errors = log::log_enabled!(log::Level::Debug).then(|| DirErrors::new(&root));
    let walked = read(&root, &opts, &mut |event| {
        if let (Some(call), ScanEvent::Entry(_)) = (&call, &event) {
            call.entries.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(errors) = &mut errors {
            errors.note(&event);
        }
        if push_error.is_none()
            && let Err(e) = arena.push(event)
        {
            push_error = Some(e);
        }
    });
    let walk_time = started.elapsed();
    drop(interrupts);
    let walked = match walked {
        Ok(walked) => walked,
        Err(gave_up) => return Ok(Err(gave_up)),
    };
    let summary = walked.map_err(|e| walk_failure(&given, opts.held_root.as_deref(), e))?;
    if let Some(e) = push_error {
        return Err(super::source::core_failure(e));
    }
    // A root that is a directory nobody may list is a permission failure
    // (exit 4), one that fails otherwise (EIO, ELOOP) a runtime error; a
    // directory below it that cannot be read is a partial read.
    if let Some(&errno) = arena.unreadable().get(&DirId::ROOT) {
        let error = io::Error::from_raw_os_error(errno);
        return Err(super::source::path_failure(&given, &error));
    }
    let rolled = Instant::now();
    let rollup = roll_up(&mut arena);
    let rollup_time = rolled.elapsed();
    let scanned = Scanned {
        arena,
        rollup,
        summary,
        elapsed: started.elapsed(),
        root,
        root_as_given: given,
        clones_asked: walk_args.clones,
        started_ns,
        finished_ns: now(walk_args)?,
        parent: None,
        incremental: None,
        volatile: None,
        fallback: None,
        source: "scan",
        full_disk_access_missing,
        stop,
        baseline,
    };
    phases(&scanned, walk_time, rollup_time);
    Ok(Ok(scanned))
}

/// `-v`: the walk and the roll-up, with counts and rates; `-vv` adds each
/// volume the walk met, its worker threads, and each worker's entries and
/// time in the provider's reads. Where the provider times listing apart from
/// reading attributes (Linux), the walk is two lines, listing and stat, that
/// share its time in the proportion the workers spent in each.
fn phases(scanned: &Scanned, walk_time: Duration, rollup_time: Duration) {
    if !log::log_enabled!(log::Level::Info) {
        return;
    }
    let summary = &scanned.summary;
    let bytes = scanned.view().node(0).allocated;
    let secs = walk_time.as_secs_f64();
    // Whole numbers per second, over at least a microsecond.
    let rate = |n: u64, secs: f64| {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let per_second = (n as f64 / secs.max(1e-6)) as u64;
        thousands(per_second)
    };
    if let Some(WalkPhases { listing, stat }) = summary.phases {
        // The walk reports no phases that sum to nothing.
        let listing_secs = secs * listing.as_secs_f64() / (listing + stat).as_secs_f64();
        let stat_secs = secs - listing_secs;
        // Directories the walk did not enter were never listed.
        let listed = summary.dirs.saturating_sub(summary.skipped_dirs);
        log::info!(
            "listing: {} directories in {listing_secs:.3} s: {} directories/s",
            thousands(listed),
            rate(listed, listing_secs),
        );
        log::info!(
            "stat: {} entries, {} MB in {stat_secs:.3} s: {} entries/s, {} MB/s",
            thousands(summary.entries),
            thousands(bytes / 1_000_000),
            rate(summary.entries, stat_secs),
            rate(bytes / 1_000_000, stat_secs),
        );
    } else {
        log::info!(
            "walk: {} entries, {} directories, {} MB in {secs:.3} s: {} entries/s, {} MB/s",
            thousands(summary.entries),
            thousands(summary.dirs),
            thousands(bytes / 1_000_000),
            rate(summary.entries, secs),
            rate(bytes / 1_000_000, secs),
        );
    }
    log::info!("roll-up: {:.3} s", rollup_time.as_secs_f64());
    for volume in scanned.arena.volumes() {
        let entered = match volume.reason {
            None => "entered".to_owned(),
            Some(reason) => format!("not entered ({})", reason.as_str()),
        };
        log::debug!(
            target: crate::log::DETAIL,
            "volume {}: {}, {entered}, {} MB, {} MB free",
            volume.mount_point.display(),
            volume.fs_type,
            thousands(volume.total_bytes / 1_000_000),
            thousands(volume.free_bytes / 1_000_000),
        );
    }
    log::debug!(target: crate::log::DETAIL, "workers: {} threads", summary.threads);
    for (n, worker) in summary.workers.iter().enumerate() {
        log::debug!(
            target: crate::log::DETAIL,
            "worker {n}: {} entries, {:.3} s busy of {secs:.3} s",
            thousands(worker.entries),
            worker.busy.as_secs_f64(),
        );
    }
}

/// `--debug`: each directory's errors, logged as the walk delivers them,
/// with the path spelled from the directories met so far.
struct DirErrors {
    root: Vec<u8>,
    dirs: HashMap<DirId, (Vec<u8>, DirId)>,
}

impl DirErrors {
    fn new(root: &Path) -> DirErrors {
        DirErrors {
            root: root.as_os_str().as_bytes().to_vec(),
            dirs: HashMap::new(),
        }
    }

    /// Records a directory, or logs an error, a vanished entry or a skip.
    fn note(&mut self, event: &ScanEvent) {
        match event {
            ScanEvent::Entry(entry) => {
                if let Some(dir) = entry.dir
                    && dir != DirId::ROOT
                {
                    self.dirs
                        .insert(dir, (entry.name.as_bytes().to_vec(), entry.parent));
                }
            }
            ScanEvent::DirClosed {
                dir,
                errno: Some(errno),
            } => log::debug!(
                "{}: {}",
                self.path(*dir, None),
                io::Error::from_raw_os_error(*errno)
            ),
            ScanEvent::Error(error) => log::debug!(
                "{}: {}",
                self.path(error.dir, Some(error.name.as_bytes())),
                io::Error::from_raw_os_error(error.errno)
            ),
            ScanEvent::Vanished { dir, name } => log::debug!(
                "{}: vanished during the scan",
                self.path(*dir, name.as_ref().map(NameRef::as_bytes))
            ),
            _ => {}
        }
    }

    /// The path of `dir`, and of `name` in it.
    fn path(&self, dir: DirId, name: Option<&[u8]>) -> String {
        let mut names: Vec<&[u8]> = name.into_iter().collect();
        let mut at = dir;
        while at != DirId::ROOT {
            let Some((name, parent)) = self.dirs.get(&at) else {
                break;
            };
            names.push(name);
            at = *parent;
        }
        let mut path = self.root.clone();
        for name in names.iter().rev() {
            if path.last() != Some(&b'/') {
                path.push(b'/');
            }
            path.extend_from_slice(name);
        }
        String::from_utf8_lossy(&path).into_owned()
    }
}

/// Whether a scan of `root` under `opts` meets the folders of `home` that
/// macOS's privacy protections cover, the Full Disk Access probe's: a root
/// that is the home, above it (`/`) or its `Library`, by any path the
/// system gives them (on macOS also the Data volume's own,
/// `/System/Volumes/Data/Users/a`, which resolving the root keeps).
fn holds_protected_folders(root: &Path, home: &Path, opts: &WalkOptions) -> bool {
    duscope_walk::reaches(root, &home.join("Library"), opts)
}

/// In an MCP tool call, whether the configuration's `[excludes]` hold at
/// most [`CHECKED_GLOBS`] patterns and [`CHECKED_GLOB_TEXT`] bytes, counted
/// before any is compiled: each glob of a set holds about 5 KiB while the
/// set is parsed, however short, and its text about 0.9 KiB a byte. A
/// pattern ending in `/` is one of those globs. From a shell nothing is
/// counted.
fn excludes_budget(args: &WalkArgs, checked: bool) -> Result<(), Failure> {
    if checked && args.config_excludes.len() > CHECKED_GLOBS {
        let failure = Failure::new(
            Exit::Usage,
            "usage",
            format!(
                "the configuration's [excludes] hold more than {CHECKED_GLOBS} globs, the most \
                 an MCP tool call compiles"
            ),
        );
        return Err(super::mcp::unquoted(failure, super::mcp::CONFIGURATION));
    }
    let configured: usize = args.config_excludes.iter().map(String::len).sum();
    if checked && configured > CHECKED_GLOB_TEXT {
        let failure = Failure::new(
            Exit::Usage,
            "usage",
            format!(
                "the configuration's [excludes] hold more than {CHECKED_GLOB_TEXT} bytes of \
                 globs, the most an MCP tool call compiles"
            ),
        );
        return Err(super::mcp::unquoted(failure, super::mcp::CONFIGURATION));
    }
    Ok(())
}

/// The walk options the flags ask for; `home` is the directory whose
/// containers `--skip-containers` leaves out. In an MCP tool call the
/// configuration's `[excludes]` hold at most [`CHECKED_GLOBS`] patterns and
/// [`CHECKED_GLOB_TEXT`] bytes and are compiled within a tool call's
/// [`Limits`], and the walk runs at most [`CHECKED_THREADS`] workers.
///
/// Beside them, the SHA-256 of each file `named` (these flags'
/// [`scan_options`]) names, of the bytes its patterns were built from:
/// each file's bytes come from `files`, the command's, which `read` (a
/// scan's is [`read_flag_file`]) fills where nothing in the command read
/// the file yet, so that the saved scan is held to the bytes it left out
/// by, however many flags name the file.
fn options(
    args: &WalkArgs,
    excludes: &[String],
    home: Option<&std::ffi::OsStr>,
    named: &ScanOptions,
    files: &PatternFiles,
    mut read: impl FnMut(&Path, &str) -> Result<Vec<u8>, Failure>,
) -> Result<(WalkOptions, BTreeMap<String, String>), Failure> {
    let mut read_once = |file: &Path, flag: &str| -> Result<Vec<u8>, Failure> {
        files.bytes(file, || read(file, flag)).as_ref().clone()
    };
    let checked = duscope_core::live::is_checked();
    excludes_budget(args, checked)?;
    let mut globs: Vec<Glob> = Vec::new();
    // For each glob, whether it leaves out directories only, which the walk
    // checks: a pattern that ended in `/`.
    let mut dirs_only: Vec<bool> = Vec::new();
    let mut add = |pattern: &str, flag: &str| -> Result<(), Failure> {
        let (glob, dirs) = exclude_pattern(pattern, flag)?;
        globs.push(glob);
        dirs_only.push(dirs);
        Ok(())
    };
    for pattern in excludes {
        add(pattern, "--exclude")?;
    }
    for (k, pattern) in args.config_excludes.iter().enumerate() {
        // The configuration's to fix, named by its place in the file.
        let at = args.config_excludes_at.get(k).map(String::as_str);
        add(pattern, "the configuration's [excludes]").map_err(|failure| {
            let failure = failure.hint(crate::cli::CONFIG_HINT).of_configuration(at);
            super::mcp::unquoted(failure, super::mcp::CONFIGURATION)
        })?;
    }
    for file in &args.exclude_from {
        let text = read_once(file, "--exclude-from")?;
        // One pattern a line, CRLF or LF; blank lines, `#` comments and the
        // blanks around a pattern are not part of any pattern.
        for line in String::from_utf8_lossy(&text).lines() {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with('#') {
                add(line, "--exclude-from")?;
            }
        }
    }
    // In a tool call the walk's globs are the configuration's alone.
    let excludes = Set::new(&globs, Limits::of(checked)).map_err(|e| {
        let failure = Failure::new(Exit::Usage, "usage", format!("--exclude: {e}"));
        super::mcp::unquoted(failure, super::mcp::CONFIGURATION)
    })?;
    let mut ignore = IgnoreRules::new();
    for file in &args.ignore_from {
        let text = read_once(file, "--ignore-from")?;
        ignore.add(&text, file).map_err(|e| {
            Failure::new(
                Exit::Usage,
                "usage",
                format!("--ignore-from {}: {e}", file.display()),
            )
        })?;
    }
    let exclude_caches = match args.caches_extra.as_deref() {
        _ if !args.exclude_caches => Vec::new(),
        None => Caches::vendored().compile(),
        // The configuration's table, where it names one: its errors are
        // the configuration's.
        Some(file) if args.caches_extra_at.is_some() => {
            let at = args.caches_extra_at.as_deref();
            let text = read_once(file, "[caches] extra")
                .map_err(|failure| failure.of_configuration(at))?;
            caches_with(file, at, text)?.compile()
        }
        // A rescan's, which the saved scan names and no configuration does:
        // its errors are the saved scan's, reported as the flags and the
        // configuration in force ask.
        Some(file) => {
            let text = read_once(file, SAVED_CACHES_EXTRA)?;
            let saved = |failure: Failure| {
                Failure {
                    message: failure
                        .message
                        .replacen("[caches] extra", SAVED_CACHES_EXTRA, 1),
                    configured: false,
                    ..failure
                }
                .hint(SAVED_TABLE_HINT)
            };
            caches_with(file, None, text).map_err(saved)?.compile()
        }
    };
    let skip_containers = if args.skip_containers {
        Some(home.map(PathBuf::from).ok_or_else(|| {
            Failure::new(
                Exit::Usage,
                "usage",
                "--skip-containers leaves out the home's containers, but HOME is not set",
            )
            .hint("Run duscope scan with HOME set, or without --skip-containers")
        })?)
    } else {
        None
    };
    let option_file_sha256 = rescan::option_file_sha256(named, |path| files.read_already(path));
    let opts = WalkOptions {
        // Each worker keeps the excludes' lazy DFA of its own.
        threads: args
            .threads
            .map_or(0, |n| if checked { n.min(CHECKED_THREADS) } else { n }),
        follow_symlinks: args.follow_symlinks,
        one_file_system: args.one_file_system,
        include_network: args.include_network,
        attrs: match args.attrs {
            AttrsArg::Basic => Attrs::Basic,
            AttrsArg::Full => Attrs::Full,
        },
        clones: !args.no_clones,
        excludes,
        dirs_only,
        ignore,
        exclude_caches,
        skip_containers,
        cancel: Arc::new(AtomicBool::new(false)),
        fallback: args.provider == Some(ProviderArg::Fallback),
        // What `-v` and `-vv` print beside the walk's own figures.
        counters: if log::log_enabled!(target: crate::log::DETAIL, log::Level::Debug) {
            Counters::Workers
        } else if log::log_enabled!(log::Level::Info) {
            Counters::Listing
        } else {
            Counters::Off
        },
        held_root: None,
    };
    Ok((opts, option_file_sha256))
}

/// The most read of a file a scan's options name: each `--exclude-from`
/// and `--ignore-from` file, and the `[caches] extra` table. A rescan reads
/// the files a saved scan names, and a saved scan may come from anyone
/// (`--trust`). No real one comes near it: most ignore files are under a
/// kilobyte, a long one (Homebrew's `.gitignore`) is 7 KB, and the vendored
/// cache rules are 2.6 KB, so a mebibyte is over a hundred times any of
/// them. It is what `explain` reads of a path's ignore files together
/// (DEV-154), whose patterns, parsed, take about 45 MB at most.
pub(super) const OPTION_FILE_CAP: u64 = 1 << 20;

/// [`cache_rules_at`], with no place in the configuration: what the tests
/// call.
#[cfg(test)]
pub(super) fn cache_rules(extra: Option<&Path>) -> Result<Caches, Failure> {
    cache_rules_at(extra, None)
}

/// The cache rules: the vendored ones, with the `[caches] extra` table
/// merged over them, the configuration's or on a rescan the saved scan's: a
/// regular file of at most [`OPTION_FILE_CAP`] bytes, links followed. `at`
/// says where the configuration names `extra` (`file:line`), for an error
/// about it.
pub(super) fn cache_rules_at(extra: Option<&Path>, at: Option<&str>) -> Result<Caches, Failure> {
    cache_rules_held(extra, at).map(|(caches, _)| caches)
}

/// [`cache_rules_at`], taking the table's bytes from `files`, the
/// command's: the rules are then those of the scan that read them, or of the
/// saved scan whose check did, whatever the file holds by now. Where neither
/// did (no `--exclude-caches`), the table is read here.
pub(super) fn cache_rules_reading(
    extra: Option<&Path>,
    at: Option<&str>,
    files: &PatternFiles,
) -> Result<Caches, Failure> {
    let Some(file) = extra else {
        return Ok(Caches::vendored());
    };
    let read = files.bytes(file, || read_flag_file(file, "[caches] extra"));
    let bytes = (read.as_ref().clone()).map_err(|failure| failure.of_configuration(at))?;
    caches_with(file, at, bytes)
}

/// [`cache_rules_at`], and what holds the rules a page of `caches` lists by:
/// the SHA-256 of the `[caches] extra` table's bytes as a scan records an
/// option file's (`option_file_sha256`), or the table's text where its
/// path names a descriptor, of which a scan records none; `None` for the
/// vendored rules alone.
pub(super) fn cache_rules_held(
    extra: Option<&Path>,
    at: Option<&str>,
) -> Result<(Caches, Option<String>), Failure> {
    let Some(file) = extra else {
        return Ok((Caches::vendored(), None));
    };
    // In an MCP tool call through descriptors, where the configuration led
    // (Config::load); from a shell by path.
    let bytes = duscope_core::live::read_regular(file, OPTION_FILE_CAP, true)
        .map_err(|e| flag_file_refused(file, "[caches] extra", &e).of_configuration(at))?;
    let (caches_extra, caches_extra_raw) = rescan::path_text(file);
    let options = ScanOptions {
        clones: true,
        one_file_system: false,
        include_network: false,
        follow_symlinks: false,
        excludes: Vec::new(),
        exclude_files: Vec::new(),
        exclude_files_raw: Vec::new(),
        ignore_files: Vec::new(),
        ignore_files_raw: Vec::new(),
        exclude_caches: true,
        caches_extra: Some(caches_extra),
        caches_extra_raw,
        skip_containers: false,
        threads: 0,
        size_kind: String::new(),
    };
    let held = rescan::option_file_sha256(&options, |_| Some(&bytes))
        .into_values()
        .next()
        .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
    Ok((caches_with(file, at, bytes)?, Some(held)))
}

/// The vendored cache rules, with the `[caches] extra` table `file` held,
/// `bytes`, merged over them; `at` is where the configuration names it.
fn caches_with(file: &Path, at: Option<&str>, bytes: Vec<u8>) -> Result<Caches, Failure> {
    // What read_to_string said.
    let text = String::from_utf8(bytes).map_err(|_| {
        caches_failure(
            at,
            &format!("{}: stream did not contain valid UTF-8", file.display()),
        )
    })?;
    let user = Caches::parse(&text, &file.display().to_string())
        .map_err(|e| caches_failure(at, &e.to_string()))?;
    Ok(Caches::vendored().merged(user))
}

/// The `[caches] extra` table refused, `message` saying why, `at` where the
/// configuration names it: the configuration's to fix.
fn caches_failure(at: Option<&str>, message: &str) -> Failure {
    let failure = Failure::new(Exit::Usage, "usage", format!("[caches] extra {message}"))
        .hint(crate::cli::CONFIG_HINT)
        .of_configuration(at);
    super::mcp::unquoted(failure, CACHES_EXTRA)
}

/// The file the configuration's `[caches] extra` names, as a tool call's
/// reply calls it.
const CACHES_EXTRA: &str = "the file the configuration's [caches] extra names";

/// An `--exclude` pattern as the walk matches it, against paths relative to
/// the root, and whether it leaves out directories only. A pattern is a
/// glob: one starting with `/` or `./` is anchored at the root; any other
/// matches at every depth (`*.tmp` matches `a/b/c.tmp`). `*` stays within a
/// path component and `**` crosses them. A trailing `/` is no part of the
/// glob: it leaves out directories only (`build/` leaves out a directory
/// named build, not a file of that name), which the walk checks
/// ([`WalkOptions::dirs_only`]). A pattern naming nothing below the root
/// (empty, `/` or `.`), or one globset cannot read (`[abc`, `a\`), is a usage
/// error.
fn exclude_pattern(pattern: &str, flag: &str) -> Result<(Glob, bool), Failure> {
    let dirs_only = pattern.ends_with('/');
    let trimmed = pattern.trim_end_matches('/');
    let (anchored, rest) = match trimmed.strip_prefix("./") {
        Some(rest) => (true, rest),
        None => (trimmed.starts_with('/'), trimmed),
    };
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() || rest == "." {
        return Err(Failure::new(
            Exit::Usage,
            "usage",
            format!("{flag} {pattern:?}: the pattern names no path below the root"),
        ));
    }
    let glob = if anchored {
        rest.to_owned()
    } else {
        format!("**/{rest}")
    };
    nesting(&glob)
        .map_err(|e| Failure::new(Exit::Usage, "usage", format!("{flag} {pattern:?}: {e}")))?;
    GlobBuilder::new(&glob)
        .literal_separator(true)
        .build()
        .map(|glob| (glob, dirs_only))
        .map_err(|e| Failure::new(Exit::Usage, "usage", format!("{flag} {pattern:?}: {e}")))
}

/// The SHA-256 of each file `options` name, of the bytes `files` holds,
/// the command's, read as a scan reads a file of patterns
/// ([`read_flag_file`]) where nothing in the command read it yet; one that
/// cannot be read, or names a descriptor, is left out. A scan records those
/// of the bytes it built its patterns from
/// ([`Baseline::option_file_sha256`]), and a saved scan answers for a verb
/// only while each file still holds them: no MCP tool names such a file,
/// so this never reads for one.
pub(super) fn option_file_sha256(
    options: &ScanOptions,
    files: &PatternFiles,
) -> BTreeMap<String, String> {
    // Named by its flag, should the scan run in the saved scan's place meet
    // a read that failed here.
    let flag = |file: &Path| {
        if options.exclude_paths().iter().any(|named| named == file) {
            "--exclude-from"
        } else if options.ignore_paths().iter().any(|named| named == file) {
            "--ignore-from"
        } else {
            "[caches] extra"
        }
    };
    rescan::option_file_sha256(options, |file| {
        let read = files.bytes(file, || read_flag_file(file, flag(file)));
        read.as_ref().as_ref().ok().cloned()
    })
}

/// The contents of a file a flag names, a regular file of at most
/// [`OPTION_FILE_CAP`] bytes, links followed: a file that cannot be read,
/// or is refused (a FIFO, a device, a directory, a longer file), is a usage
/// error to the scan. A scan reads its `[caches] extra` table here too, so
/// it is read as [`cache_rules_at`] reads it: in an MCP tool call through
/// descriptors (though no tool call names a file a scan's options read);
/// from a shell by path. What fills a command's [`PatternFiles`] for its
/// scans and their checks.
pub(super) fn read_flag_file(file: &Path, flag: &str) -> Result<Vec<u8>, Failure> {
    duscope_core::live::read_regular(file, OPTION_FILE_CAP, true)
        .map_err(|e| flag_file_refused(file, flag, &e))
}

/// The failure of `file`, which `flag` names (`[caches] extra` for the
/// configuration's key, [`SAVED_CACHES_EXTRA`] for a saved scan's),
/// refused by its read (`e`): as any file the command line names
/// ([`super::named_file_failure`]).
pub(super) fn flag_file_refused(file: &Path, flag: &str, e: &io::Error) -> Failure {
    let message = format!("{flag} {}: {e}", file.display());
    if flag == SAVED_CACHES_EXTRA {
        super::named_file_failure(super::Named::Saved(SAVED_TABLE_HINT), file, message, e)
    } else if flag.starts_with('[') {
        let failure = super::named_file_failure(super::Named::Configuration, file, message, e);
        super::mcp::unquoted(failure, CACHES_EXTRA)
    } else {
        super::named_file_failure(super::Named::Flag(flag), file, message, e)
    }
}

/// The `[caches] extra` table a saved scan names, which a rescan reads
/// again, as its errors call it.
pub(super) const SAVED_CACHES_EXTRA: &str = "the saved scan's [caches] extra";

/// What a rescan whose saved scan names a table it cannot use is told.
const SAVED_TABLE_HINT: &str = "Put back the file the saved scan's [caches] extra names, or run \
                                duscope scan --save to measure the tree with today's configuration";

/// The failure a walk error is: a missing root is exit 3, an unreadable
/// one exit 4, a cancelled walk 130. `held` is the walk's hold on the root,
/// if it had one, which says what stands in a changed root's place.
fn walk_failure(root: &Path, held: Option<&HeldRoot>, error: WalkError) -> Failure {
    match error {
        WalkError::Root { source, .. } => super::source::path_failure(root, &source),
        WalkError::Cancelled => {
            Failure::new(Exit::Interrupted, "interrupted", "the scan was interrupted")
        }
        WalkError::RootChanged { .. } => held_root_changed(root, held),
        WalkError::NoProvider => Failure::new(
            Exit::Usage,
            "not_available",
            "this platform has no scanner; duscope runs on Linux and macOS",
        ),
        other => Failure::new(Exit::Runtime, "io_error", other.to_string()),
    }
}

/// Ctrl-C while a tree is read: a scan's walk, or the file `import` reads.
/// While armed, SIGINT sets `flag`, the walk's cancellation flag, and the
/// process's Ctrl-C watcher reports it and ends the process with exit 130
/// at once ([`interrupted`]). Nothing is written until the tree is read, so
/// there is nothing to finish first; waiting for the walk to wind down took
/// over 200 ms on machines whose timers overshoot, and an import's read of
/// a pipe or a terminal, which the kernel restarts after the handler
/// (`SA_RESTART`), may never end. The watcher is one thread for the
/// process, started by the first scan armed, which blocks until a Ctrl-C
/// without polling and takes it to the scans armed when it came: a second
/// scan in one process (a rescan that falls back to a full scan, the
/// viewer's `r`) neither waits on the first one's watcher nor leaves a
/// thread behind, and a Ctrl-C reaches the scan armed now, never one that
/// stood down. Dropping the guard once the tree is read stands the scan
/// down; it waits for an exit begun, so a Ctrl-C while the output is
/// written lets it finish rather than cut it off from another thread. A
/// later Ctrl-C, while no other scan is armed, still sets the flag, which
/// the index write reads and arms itself ([`write_index`]), stopping it and
/// removing its temporary file before the process exits 130; an output
/// waiting on a full pipe goes on waiting, since the kernel restarts its
/// write after the handler, and the save stops once the pipe drains. That
/// holds for one scan a command: where a command runs two (a rescan whose
/// incremental walk gives up and falls back to a full scan), a Ctrl-C after
/// the first stood down and before the second is armed sets the first
/// one's flag, which nothing reads again, and the second runs and saves
/// unless a second Ctrl-C stops it. Where SIGINT was
/// inherited ignored (a background job), nothing is installed; where the
/// watcher cannot be started, SIGINT gets back the action the handler
/// replaced. Either way Ctrl-C keeps its usual effect.
pub(super) struct Interrupts {
    pub(super) flag: Arc<AtomicBool>,
    /// The scan's Ctrl-C, while armed; dropping it stands the scan down.
    #[cfg_attr(not(test), allow(dead_code))] // held for its drop
    watch: Option<duscope_walk::InterruptWatch>,
}

impl Interrupts {
    /// The walk's flag, `flag`, which Ctrl-C does not set.
    pub(super) fn unarmed(flag: Arc<AtomicBool>) -> Interrupts {
        Interrupts { flag, watch: None }
    }

    pub(super) fn arm() -> Interrupts {
        let flag = Arc::new(AtomicBool::new(false));
        let watch = duscope_walk::watch_interrupt(&flag, interrupted)
            .ok()
            .flatten();
        Interrupts { flag, watch }
    }

    /// Whether Ctrl-C is armed for the scan.
    #[cfg(test)]
    pub(super) fn is_armed(&self) -> bool {
        self.watch.is_some()
    }
}

/// A Ctrl-C while a tree is read: reported, and the process ends with exit
/// 130 at once.
fn interrupted() {
    report_interrupt();
    std::process::exit(i32::from(Exit::Interrupted.code()));
}

/// Reports Ctrl-C: one line on stderr, once, whatever the format. A save
/// that SIGTERM or SIGHUP stopped ([`write_index`]) is reported alike, and
/// the process then ends by that signal, its default action put back, as
/// it would have ended without duscope's handler, its save's file removed.
pub fn report_interrupt() {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if !REPORTED.swap(true, Ordering::SeqCst) {
        crate::out::stderr_line("duscope: interrupted");
    }
    if let Some(ending @ (duscope_walk::Ending::Terminate | duscope_walk::Ending::HangUp)) =
        ending()
    {
        duscope_walk::end_by(ending);
    }
}

/// The root a scan walks, absolute, of `given` (relative to `cwd`), and,
/// for a root an MCP tool call bound, the hold on it. A root given as a
/// symbolic link, or through one, is read as the path it leads to; the
/// envelope keeps the path as given beside it; it is held once its options
/// are read ([`hold_root`]). A root an MCP tool call bound is resolved
/// already, and read as bound: it is held open through descriptors
/// ([`super::source::live_hold`]), and the walk reads what it holds, its
/// entry, its volume and its tree, whatever its path leads to by then
/// (P5-SEC-07). One that is gone is `scan_not_found`, as a walk of it would
/// be; one with a symbolic link or a file in a directory's place on the
/// way, `path_changed`, as is one that is itself a symbolic link, or a file
/// gone or replaced by a directory, once the walk reads it
/// ([`held_root_changed`]).
fn walk_root(cwd: &Path, given: &Path) -> Result<(PathBuf, Option<Arc<HeldRoot>>), Failure> {
    if super::mcp::bound_roots().is_some() {
        let root = cwd.join(given);
        let held = match super::source::live_hold(&root)? {
            Some(held) => Some(Arc::new(held)),
            // `/`, which no link can stand in for.
            None if root.parent().is_none() => None,
            None => return Err(super::source::missing_path(&root)),
        };
        return Ok((root, held));
    }
    let ResolvedPath { real: root, .. } = resolve_path(cwd, given);
    unresolved_link(&root, given)?;
    Ok((root, None))
}

/// The hold on `root`, the root of a scan from a shell, resolved from
/// `given`: opened through descriptors from `/` with no link followed
/// ([`duscope_core::live::hold`]), so the walk reads the directory the path
/// was resolved to, its entry, its volume and its tree, whatever the path
/// leads to by then; `None` for `/`, which no link can stand in for. One
/// that cannot be held fails as the walk of it would have: nothing there,
/// or a file in a directory's place on the way, is `scan_not_found`; a
/// symbolic link in its place or in a directory's on the way, since it was
/// resolved, `path_changed` ([`root_changed`]); one that cannot be opened,
/// as [`walk_failure`] says.
fn hold_root(root: &Path, given: &Path) -> Result<Option<Arc<HeldRoot>>, Failure> {
    let unheld = |source: io::Error| {
        walk_failure(
            given,
            None,
            WalkError::Root {
                path: root.to_owned(),
                source,
            },
        )
    };
    match duscope_core::live::hold(root) {
        Ok(Some(held)) => Ok(Some(Arc::new(held))),
        Ok(None) if root.parent().is_none() => Ok(None),
        Ok(None) => Err(unheld(io::ErrorKind::NotFound.into())),
        // A link on the way, or in the root's place: answered for where
        // it leads, as the stat that follows it found it.
        Err(duscope_core::live::Unread::Changed { .. }) => match std::fs::metadata(root) {
            Err(e) => Err(super::source::followed_failure(given, &e)),
            Ok(_) => Err(root_changed(given)),
        },
        Err(duscope_core::live::Unread::Io { source, .. }) => Err(unheld(source)),
    }
}

/// `path_changed`: the walk found the root changed since it was held. That
/// is a file's alone, which the walk reads by name: a directory it reads
/// through its own descriptor. What `held` finds there now says which change
/// it was: nothing, a directory, or a symbolic link ([`root_changed`]). A
/// file is there again where it came back between the two looks, and the
/// error then says only that it changed.
fn held_root_changed(root: &Path, held: Option<&HeldRoot>) -> Failure {
    let what = match held.map(HeldRoot::stat) {
        Some(Err(e)) if e.kind() == io::ErrorKind::NotFound => {
            "is no longer the file it was: it is gone"
        }
        Some(Ok(now)) if now.kind == duscope_walk::Kind::Dir => {
            "is no longer the file it was: a directory stands in its place"
        }
        // A tool call holds its root without following a link, so a root
        // that is one is read as one by every call: the path itself must
        // change. A root gone since, or one a shell resolved, may read
        // otherwise next time.
        Some(Ok(now)) if now.kind == duscope_walk::Kind::Symlink => {
            let changed = root_changed(root);
            return if super::mcp::bound_roots().is_some() {
                changed.not_retryable()
            } else {
                changed
            };
        }
        _ => "changed as the scan began",
    };
    Failure::new(
        Exit::Runtime,
        "path_changed",
        format!("{} {what}; nothing was scanned", root.display()),
    )
    .hint("Name the path again as it is now")
}

/// `path_changed`: the root, as a tool call bound it or a scan resolved it,
/// is no longer the directory it was, a symbolic link in its place or on the
/// way to it.
fn root_changed(root: &Path) -> Failure {
    Failure::new(
        Exit::Runtime,
        "path_changed",
        format!(
            "{} is no longer the directory it was: a symbolic link stands in its place, or in \
             a directory's on the way to it; nothing was scanned",
            root.display()
        ),
    )
    .hint("Name the directory again as it is now")
}

/// The failure of a root that is still a symbolic link once resolved,
/// where scanning the link itself would report a few bytes as a success:
/// answered as the path it leads to is ([`super::source::followed_failure`]).
/// One that leads nowhere is missing (exit 3), as is one that leads under
/// a file; one that leads under a directory this user cannot search is
/// denied (exit 4); one that loops, a runtime error. A root too long for a
/// lookup by path (past macOS's 1,024 bytes, or Linux's 4,095) is answered
/// as a shorter one where it is a symbolic link
/// ([`super::source::long_root_link`]).
fn unresolved_link(root: &Path, given: &Path) -> Result<(), Failure> {
    let entry = std::fs::symlink_metadata(root);
    if let Err(e) = &entry
        && e.kind() == io::ErrorKind::InvalidFilename
    {
        return super::source::long_root_link(root, given, e);
    }
    let is_link = entry.is_ok_and(|m| m.file_type().is_symlink());
    match std::fs::metadata(root) {
        Err(e) if is_link && e.kind() == io::ErrorKind::NotFound => Err(super::source::missing(
            format!("{} is a symbolic link to nothing", given.display()),
        )),
        Err(e) if is_link => Err(super::source::followed_failure(given, &e)),
        _ => Ok(()),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::fs::{self, OpenOptions};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use clap::Parser;
    use duscope_core::CoreError;
    use duscope_core::arena::Arena;
    use duscope_core::index::{Index, ScanId, index_path};
    use duscope_core::query::{SizeKind, TreeView as _};
    use duscope_core::rollup::roll_up;
    use duscope_walk::{Attrs, DirId, MemProvider, ScanEvent, WalkOptions, walk_with};

    use duscope_testkit::TestEnv;

    use super::{
        DirErrors, OPTION_FILE_CAP, Scanned, cache_rules, excluded, read_flag_file, save_hint,
        scan_block, warnings, write_index,
    };
    use crate::cli::{Cli, Verb};
    use crate::out::{Format, Output, Units};
    use crate::verbs::query::top_envelope;
    use crate::verbs::source::{Source, saved_block, source_reading, usable_with};
    use crate::verbs::{Exit, Failure};

    /// A scan of a small in-memory tree; without its volume when `volume`
    /// is false.
    fn scanned(volume: bool) -> Scanned {
        let mut tree = MemProvider::new("/t");
        tree.file("a", 10);
        let mut arena = Arena::new(Attrs::Basic);
        let summary = walk_with(&tree, Path::new("/t"), &WalkOptions::default(), |event| {
            if volume || !matches!(event, ScanEvent::Volume(_)) {
                arena.push(event).unwrap();
            }
        })
        .unwrap();
        let rollup = roll_up(&mut arena);
        Scanned {
            arena,
            rollup,
            summary,
            elapsed: Duration::ZERO,
            root: "/t".into(),
            root_as_given: "/t".into(),
            clones_asked: false,
            started_ns: 0,
            finished_ns: 0,
            parent: None,
            incremental: None,
            volatile: None,
            fallback: None,
            source: "scan",
            full_disk_access_missing: false,
            stop: std::sync::Arc::default(),
            baseline: duscope_core::rescan::Baseline::default(),
        }
    }

    /// A verb's own hint goes to a save that failed; a refused save (a
    /// linked `scans`) keeps the hint that says how to put it right, and a
    /// stopped one (Ctrl-C, a tool call's deadline) gets none.
    #[test]
    fn p5_cli_03_a_refused_or_stopped_save_keeps_its_own_hint() {
        let hint = "Rerun with --no-save";
        let failed = Failure::new(Exit::Runtime, "index_write_failed", "disk full")
            .hint("Run duscope scan --save again");
        assert_eq!(save_hint(failed, hint).hint.as_deref(), Some(hint));
        let refused = crate::verbs::source::core_failure(CoreError::LinkedScans("/x/scans".into()));
        let own = refused.hint.clone();
        assert!(own.is_some());
        assert_eq!(save_hint(refused, hint).hint, own);
        let stopped = Failure::new(Exit::Interrupted, "interrupted", "interrupted");
        assert_eq!(save_hint(stopped, hint).hint, None);
    }

    #[test]
    fn p4_tui_06_a_scan_of_slash_spells_the_paths_it_left_out_with_one_slash() {
        let mut tree = MemProvider::new("/");
        tree.file("skip/a", 10).file("keep/b", 10);
        let skip = globset::Glob::new("skip").unwrap();
        let opts = WalkOptions {
            excludes: super::Set::new([&skip], super::Limits::Shell).unwrap(),
            ..WalkOptions::default()
        };
        let mut arena = Arena::new(Attrs::Basic);
        let summary = walk_with(&tree, Path::new("/"), &opts, |event| {
            arena.push(event).unwrap();
        })
        .unwrap();
        let rollup = roll_up(&mut arena);
        // What a scan run now says.
        assert_eq!(
            excluded(&arena, Path::new("/"), None)
                .0
                .iter()
                .map(|row| row.path.as_str())
                .collect::<Vec<_>>(),
            ["/skip"]
        );
        // What the same scan says once saved.
        let dir = tempfile::tempdir().unwrap();
        let scanned = Scanned {
            arena,
            rollup,
            summary,
            elapsed: Duration::ZERO,
            root: "/".into(),
            root_as_given: "/".into(),
            clones_asked: false,
            started_ns: 0,
            finished_ns: 0,
            parent: None,
            incremental: None,
            volatile: None,
            fallback: None,
            source: "scan",
            full_disk_access_missing: false,
            stop: std::sync::Arc::default(),
            baseline: duscope_core::rescan::Baseline::default(),
        };
        let Some(Verb::Scan(args)) = Cli::try_parse_from(["duscope", "scan", "/"]).unwrap().verb
        else {
            panic!("not scan");
        };
        let id = ScanId::new(b"/", 0, [0; 8]);
        write_index(&scanned, &args.walk, &[], &id, dir.path()).unwrap();
        let index = Index::open(&index_path(dir.path(), &id)).unwrap();
        let block = saved_block(&index, SizeKind::Allocated);
        assert_eq!(
            block
                .excluded
                .iter()
                .map(|row| row.path.as_str())
                .collect::<Vec<_>>(),
            ["/skip"]
        );
    }

    #[test]
    fn p4_tui_06_a_scan_of_slash_spells_a_logged_path_with_one_slash() {
        let errors = DirErrors::new(Path::new("/"));
        assert_eq!(errors.path(DirId::ROOT, Some(b"name")), "/name");
        assert_eq!(errors.path(DirId::ROOT, None), "/");
        let errors = DirErrors::new(Path::new("/tree"));
        assert_eq!(errors.path(DirId::ROOT, Some(b"name")), "/tree/name");
    }

    #[test]
    fn p1_cli_02_fs_type_is_null_without_a_volume() {
        let Some(Verb::Scan(args)) = Cli::try_parse_from(["duscope", "scan", "/t"]).unwrap().verb
        else {
            panic!("not scan");
        };
        let block = |scanned: &Scanned| {
            serde_json::to_value(scan_block(scanned, &args.walk, SizeKind::Allocated, None))
                .unwrap()
        };
        assert_eq!(block(&scanned(true))["fs_type"], "mem");
        assert_eq!(block(&scanned(false))["fs_type"], serde_json::Value::Null);
    }

    #[test]
    fn p1_walk_07_clones_unavailable_warns_only_when_clones_were_asked() {
        let codes =
            |scanned: &Scanned| warnings(scanned).iter().map(|w| w.code).collect::<Vec<_>>();
        let mut scanned = scanned(true);
        scanned.summary.clones_unavailable = true;
        // Clones on by default, on a filesystem without clone ids: quiet.
        assert!(codes(&scanned).is_empty());
        scanned.clones_asked = true;
        assert_eq!(codes(&scanned), ["clones_unavailable"]);
        let warning = &warnings(&scanned)[0];
        assert!(warning.message.contains("--clones"), "{}", warning.message);
        assert!(warning.hint.is_some());
        scanned.summary.clones_unavailable = false;
        assert!(codes(&scanned).is_empty());
    }

    #[test]
    fn p5_walk_03_dataless_files_warn_dataless_present() {
        // Two cloud placeholders, as the macOS provider reads them (the
        // mocked attributes: no runner holds an evicted iCloud file).
        let mut tree = MemProvider::new("/t");
        tree.file("local.txt", 10)
            .dataless("Documents/report.pdf", 3_000_000)
            .dataless("Documents/slides.key", 2_000_000);
        let mut arena = Arena::new(Attrs::Basic);
        let summary = walk_with(&tree, Path::new("/t"), &WalkOptions::default(), |event| {
            arena.push(event).unwrap();
        })
        .unwrap();
        let rollup = roll_up(&mut arena);
        let mut placeholders = Scanned {
            arena,
            rollup,
            summary,
            elapsed: Duration::ZERO,
            root: "/t".into(),
            root_as_given: "/t".into(),
            clones_asked: false,
            started_ns: 0,
            finished_ns: 0,
            parent: None,
            incremental: None,
            volatile: None,
            fallback: None,
            source: "scan",
            full_disk_access_missing: false,
            stop: std::sync::Arc::default(),
            baseline: duscope_core::rescan::Baseline::default(),
        };
        let found = warnings(&placeholders);
        let dataless = found.iter().find(|w| w.code == "dataless_present").unwrap();
        assert_eq!(dataless.count, Some(2));
        assert!(
            dataless.message.contains("5,000,000"),
            "{}",
            dataless.message
        );
        assert!(
            dataless
                .hint
                .as_deref()
                .unwrap()
                .contains("duscope summary")
        );
        assert_eq!(found.len(), 1);
        // The probe's verdict, which `scan` sets for a root holding the home.
        placeholders.full_disk_access_missing = true;
        let codes: Vec<&str> = warnings(&placeholders).iter().map(|w| w.code).collect();
        assert_eq!(codes, ["dataless_present", "full_disk_access_missing"]);
        // A scan without placeholders warns of none.
        let plain = scanned(true);
        assert!(warnings(&plain).is_empty());
    }

    /// A tree whose directories named `auto` read as Linux reads an
    /// automount point not yet triggered.
    struct Points<'a>(&'a MemProvider);

    impl duscope_walk::Provider for Points<'_> {
        fn read_dir(
            &self,
            dir: &duscope_walk::DirHandle,
            opts: &WalkOptions,
            out: &mut Vec<duscope_walk::Entry>,
            errs: &mut Vec<duscope_walk::ScanError>,
        ) -> std::io::Result<()> {
            let start = out.len();
            self.0.read_dir(dir, opts, out, errs)?;
            for entry in &mut out[start..] {
                if entry.name.as_bytes() == b"auto" {
                    entry.boundary = duscope_walk::Boundary::Mount;
                }
            }
            Ok(())
        }

        fn untriggered_automount(&self, entry: &duscope_walk::Entry) -> bool {
            entry.boundary == duscope_walk::Boundary::Mount
        }

        fn volume(&self, path: &Path) -> std::io::Result<duscope_walk::VolumeInfo> {
            self.0.volume(path)
        }

        fn root(&self, path: &Path, opts: &WalkOptions) -> std::io::Result<duscope_walk::Entry> {
            self.0.root(path, opts)
        }
    }

    #[test]
    fn p5_walk_06_skipped_automount_points_count_in_mounts_excluded() {
        let mut tree = MemProvider::new("/t");
        tree.file("auto/inside", 10)
            .file("a/auto/inside", 10)
            .file("a/x/f", 10);
        let mut arena = Arena::new(Attrs::Basic);
        let summary = walk_with(
            &Points(&tree),
            Path::new("/t"),
            &WalkOptions::default(),
            |event| arena.push(event).unwrap(),
        )
        .unwrap();
        let rollup = roll_up(&mut arena);
        let mut scanned = scanned(true);
        (scanned.arena, scanned.rollup, scanned.summary) = (arena, rollup, summary);
        let mounts = |found: Vec<super::Warning>| {
            let mut found: Vec<_> = found
                .into_iter()
                .filter(|w| w.code == "mounts_excluded")
                .collect();
            assert!(found.len() <= 1, "{found:?}");
            found.pop().map(|w| (w.count, w.message))
        };
        let both = Some((
            Some(2),
            "2 automount points the kernel had not mounted (each flagged automount) were not \
             entered"
                .to_owned(),
        ));
        // The scan run now, and the same scan saved, read at its root.
        assert_eq!(mounts(warnings(&scanned)), both);
        let Some(Verb::Scan(args)) = Cli::try_parse_from(["duscope", "scan", "/t"]).unwrap().verb
        else {
            panic!("not scan");
        };
        let dir = tempfile::tempdir().unwrap();
        let id = ScanId::new(b"/t", 0, [0; 8]);
        write_index(&scanned, &args.walk, &[], &id, dir.path()).unwrap();
        let saved = |rel: &[&[u8]]| {
            let index = Index::open(&index_path(dir.path(), &id)).unwrap();
            let base = index.lookup(rel.iter().copied()).unwrap();
            let source = Source::Saved {
                index: Box::new(index),
                base,
                unreadable: 0,
                stale: None,
            };
            mounts(source.warnings(&args.walk))
        };
        assert_eq!(saved(&[]), both);
        // Read at a path, a saved scan counts the points under it.
        assert_eq!(
            saved(&[b"a"]),
            Some((
                Some(1),
                "1 automount points the kernel had not mounted (each flagged automount) were \
                 not entered"
                    .to_owned()
            ))
        );
        assert_eq!(saved(&[b"a", b"x"]), None);
        // Beside volumes not entered, each is named for what it is.
        let mixed = super::quality_warnings(
            0,
            super::Mounts {
                volumes: 3,
                automount_points: 2,
            },
            0,
        );
        assert_eq!(
            mounts(mixed),
            Some((
                Some(5),
                "3 mounted filesystems were not entered (scan.volumes says why), nor 2 automount \
                 points the kernel had not mounted (each flagged automount)"
                    .to_owned()
            ))
        );
        let volumes = super::quality_warnings(
            0,
            super::Mounts {
                volumes: 3,
                automount_points: 0,
            },
            0,
        );
        assert_eq!(
            mounts(volumes),
            Some((
                Some(3),
                "3 mounted filesystems were not entered (scan.volumes says why)".to_owned()
            ))
        );
    }

    #[test]
    fn p5_walk_03_the_probe_runs_for_roots_holding_the_home_library() {
        let home = Path::new("/Users/a");
        let opts = WalkOptions::default();
        for root in ["/", "/Users", "/Users/a", "/Users/a/Library"] {
            assert!(
                super::holds_protected_folders(Path::new(root), home, &opts),
                "{root}"
            );
        }
        for root in [
            "/Users/a/Documents",
            "/Users/b",
            "/Users/a/Library/Caches",
            "/tmp",
        ] {
            assert!(
                !super::holds_protected_folders(Path::new(root), home, &opts),
                "{root}"
            );
        }
    }

    #[test]
    fn p1_walk_08_a_vanished_file_increments_vanished_count() {
        /// `ENOENT`, 2 on Linux and macOS alike.
        const ENOENT: i32 = 2;
        let mut tree = MemProvider::new("/t");
        tree.file("kept", 10)
            .file("gone", 10)
            .unstatable("gone", ENOENT);
        let mut arena = Arena::new(Attrs::Basic);
        let summary = walk_with(&tree, Path::new("/t"), &WalkOptions::default(), |event| {
            arena.push(event).unwrap();
        })
        .unwrap();
        let rollup = roll_up(&mut arena);
        let scanned = Scanned {
            arena,
            rollup,
            summary,
            elapsed: Duration::ZERO,
            root: "/t".into(),
            root_as_given: "/t".into(),
            clones_asked: false,
            started_ns: 0,
            finished_ns: 0,
            parent: None,
            incremental: None,
            volatile: None,
            fallback: None,
            source: "scan",
            full_disk_access_missing: false,
            stop: std::sync::Arc::default(),
            baseline: duscope_core::rescan::Baseline::default(),
        };
        let Some(Verb::Scan(args)) = Cli::try_parse_from(["duscope", "scan", "/t"]).unwrap().verb
        else {
            panic!("not scan");
        };
        let output = Output {
            format: Format::Json,
            color: false,
            units: Units::default(),
            null: false,
            header: false,
            quiet: false,
            fields: None,
            file: None,
            max_chars: 0,
            spill_dir: None,
            capture: None,
        };
        let fresh = super::super::source::Source::Fresh {
            scanned: Box::new(scanned),
            save: None,
            not_saved: None,
        };
        let (envelope, _, _) =
            top_envelope(fresh, &args.walk, None, "scan", true, true, None, &output).unwrap();
        assert_eq!(envelope.scan.vanished_count, 1);
        assert_eq!(envelope.scan.error_count, 0);
        let warning = envelope
            .warnings
            .iter()
            .find(|w| w.code == "vanished")
            .unwrap();
        assert_eq!(warning.count, Some(1));
        // The file that vanished is not a row.
        assert_eq!(envelope.entries.len(), 1);
    }

    /// A FIFO and a writer blocked opening it, which wakes only once the
    /// FIFO is opened for reading: the witness of an open. A read that
    /// opens it gets no bytes and the end of the file, so it does not block.
    pub(in crate::verbs) struct Witness {
        pub(in crate::verbs) fifo: PathBuf,
        woke: mpsc::Receiver<()>,
        seen: Cell<bool>,
        writer: Option<thread::JoinHandle<()>>,
    }

    impl Witness {
        pub(in crate::verbs) fn new(env: &TestEnv, fifo: PathBuf) -> Witness {
            let made = env.command("mkfifo").arg(&fifo).status().unwrap();
            assert!(made.success(), "mkfifo {}", fifo.display());
            let (tx, woke) = mpsc::channel();
            let path = fifo.clone();
            let writer = thread::spawn(move || {
                let _open = OpenOptions::new().write(true).open(&path);
                let _ = tx.send(());
            });
            // Time for the writer to block in open(2).
            thread::sleep(Duration::from_millis(100));
            Witness {
                fifo,
                woke,
                seen: Cell::new(false),
                writer: Some(writer),
            }
        }

        /// Whether the FIFO was opened for reading since the writer
        /// blocked.
        pub(in crate::verbs) fn opened(&self) -> bool {
            if self.woke.recv_timeout(Duration::from_millis(200)).is_ok() {
                self.seen.set(true);
            }
            self.seen.get()
        }
    }

    impl Drop for Witness {
        /// Opens the FIFO for reading where nothing has, which wakes the
        /// writer still blocked, and waits for it. The open reads and
        /// writes, so it never waits itself (a writer that woke just before
        /// it and closed leaves no writer for an open for reading alone to
        /// meet), and it stays open until the writer has ended, so a writer
        /// that has yet to open finds it too.
        fn drop(&mut self) {
            let _read = (!self.seen.get() && self.woke.try_recv().is_err())
                .then(|| OpenOptions::new().read(true).write(true).open(&self.fifo));
            if let Some(writer) = self.writer.take() {
                let _ = writer.join();
            }
        }
    }

    /// The failure's code and message.
    fn refusal(failure: &super::Failure) -> (&str, &str) {
        (failure.code, failure.message.as_str())
    }

    #[test]
    fn p5_sec_01_a_pattern_or_caches_file_that_is_not_a_regular_file_is_refused() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        // A FIFO, refused without being opened: it never blocks the read.
        let fifo = Witness::new(&env, dir.join("fifo"));
        let named = fifo.fifo.display();
        let failure = read_flag_file(&fifo.fifo, "--exclude-from").unwrap_err();
        assert_eq!(
            refusal(&failure),
            (
                "usage",
                format!("--exclude-from {named}: not a regular file").as_str()
            )
        );
        let failure = cache_rules(Some(&fifo.fifo)).unwrap_err();
        assert_eq!(
            refusal(&failure),
            (
                "usage",
                format!("[caches] extra {named}: not a regular file").as_str()
            )
        );
        assert!(!fifo.opened(), "the FIFO was opened");
        // A link to a device is followed, and the device refused unread.
        let zero = dir.join("zero");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        let failure = read_flag_file(&zero, "--ignore-from").unwrap_err();
        assert_eq!(
            refusal(&failure),
            (
                "usage",
                format!("--ignore-from {}: not a regular file", zero.display()).as_str()
            )
        );
        assert_eq!(cache_rules(Some(&zero)).unwrap_err().code, "usage");
        // A directory.
        let failure = read_flag_file(&dir, "--exclude-from").unwrap_err();
        assert_eq!(
            refusal(&failure),
            (
                "usage",
                format!("--exclude-from {}: is a directory", dir.display()).as_str()
            )
        );
    }

    #[test]
    fn p5_sec_01_a_pattern_or_caches_file_past_its_cap_is_refused() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        // Sparse: a length, no blocks.
        let at_cap = dir.join("at-cap");
        fs::File::create(&at_cap)
            .unwrap()
            .set_len(OPTION_FILE_CAP)
            .unwrap();
        let past = dir.join("past");
        fs::File::create(&past)
            .unwrap()
            .set_len(OPTION_FILE_CAP + 1)
            .unwrap();
        assert_eq!(
            read_flag_file(&at_cap, "--exclude-from").unwrap().len() as u64,
            OPTION_FILE_CAP
        );
        let too_long = format!("more than {OPTION_FILE_CAP} bytes, the most read of this file");
        let failure = read_flag_file(&past, "--exclude-from").unwrap_err();
        assert_eq!(
            refusal(&failure),
            (
                "usage",
                format!("--exclude-from {}: {too_long}", past.display()).as_str()
            )
        );
        let failure = cache_rules(Some(&past)).unwrap_err();
        assert_eq!(
            refusal(&failure),
            (
                "usage",
                format!("[caches] extra {}: {too_long}", past.display()).as_str()
            )
        );
        // The vendored rules are far from it.
        assert!(duscope_core::rules::CACHES_TOML.len() as u64 * 100 < OPTION_FILE_CAP);
    }

    /// Runs `scan --save --json` of `path` as from a shell, in this
    /// process, `change` run once its root is resolved: the exit code and
    /// the envelope.
    fn shell_scan(
        env: &TestEnv,
        path: &Path,
        change: impl FnOnce() + 'static,
    ) -> (u8, serde_json::Value) {
        crate::verbs::source::BETWEEN_READS
            .with(|hook| *hook.borrow_mut() = Some(Box::new(change)));
        let argv: Vec<std::ffi::OsString> = vec![
            "duscope".into(),
            "scan".into(),
            "--save".into(),
            "--json".into(),
            "--index-dir".into(),
            env.index_dir().into(),
            "--config".into(),
            "none".into(),
            path.into(),
        ];
        let (code, written) = crate::run_captured(argv);
        (code, serde_json::from_slice(&written).unwrap())
    }

    /// The saved scans in the index directory.
    fn saved_count(env: &TestEnv) -> usize {
        fs::read_dir(env.index_dir().join("scans"))
            .map_or(0, |entries| entries.filter_map(Result::ok).count())
    }

    #[test]
    fn p5_sec_12_a_root_swapped_for_a_link_after_its_resolution_saves_nothing() {
        // A scan from a shell holds the root it resolved, through
        // descriptors from `/` with no link followed, and reads what it
        // holds: a root, or a directory on the way to it, swapped for a link
        // to another directory once the path is resolved is `path_changed`,
        // and nothing is read or saved.
        let env = TestEnv::new();
        let base = env.tmp_dir().canonicalize().unwrap();
        let (root, outside) = (base.join("root"), base.join("outside"));
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/own.txt"), b"x").unwrap();
        fs::create_dir_all(outside.join("sub")).unwrap();
        fs::write(outside.join("sub/secret"), vec![0u8; 7777]).unwrap();
        let aside = base.join("root.d");
        for scanned in [root.clone(), root.join("sub")] {
            let (from, to, link) = (root.clone(), aside.clone(), outside.clone());
            let (code, envelope) = shell_scan(&env, &scanned, move || {
                fs::rename(&from, &to).unwrap();
                std::os::unix::fs::symlink(&link, &from).unwrap();
            });
            assert_eq!(code, Exit::Runtime.code(), "{envelope:#}");
            assert_eq!(envelope["error"]["code"], "path_changed", "{envelope:#}");
            assert_eq!(saved_count(&env), 0, "{}", scanned.display());
            fs::remove_file(&root).unwrap();
            fs::rename(&aside, &root).unwrap();
        }
        // Unchanged, the root is read and saved as before.
        let (code, envelope) = shell_scan(&env, &root.join("sub"), || {});
        assert_eq!(code, 0, "{envelope:#}");
        assert_eq!(envelope["scan"]["file_count"], 1, "{envelope:#}");
        assert_eq!(saved_count(&env), 1);
    }

    #[test]
    fn p5_cli_06_the_saved_options_record_the_exclude_dialect_where_it_counts() {
        // The key a scan saves is the key a rescan and `usable_with` read:
        // present, `glob`, where a pattern ending in `/` or an
        // `--exclude-from` file is among the options; absent elsewhere, so
        // those options are saved as an earlier build saved them.
        let (key, glob) = super::EXCLUDE_DIALECT;
        for (args, marked) in [
            (&["--exclude", "build/"][..], true),
            (&["--exclude-from", "/list"][..], true),
            (&["--exclude", "build", "--ignore-from", "/i"][..], false),
            (&[][..], false),
        ] {
            let argv = ["duscope", "scan"].iter().chain(args).chain(&["/t"]);
            let Some(Verb::Scan(scan)) = Cli::try_parse_from(argv).unwrap().verb else {
                panic!("not scan");
            };
            let options = super::scan_options(&scan.walk, &scan.exclude);
            let saved = super::saved_options(&scan.walk, &scan.exclude);
            let value: serde_json::Value = serde_json::from_str(&saved).unwrap();
            assert_eq!(value.get(key).is_some(), marked, "{args:?}: {saved}");
            if marked {
                assert_eq!(value[key], glob, "{saved}");
                let mut before = value.clone();
                before.as_object_mut().unwrap().remove(key);
                let before = before.to_string();
                assert!(super::excludes_read_otherwise(&options, &before));
                assert!(!super::excludes_read_otherwise(&options, &saved));
            } else {
                assert_eq!(saved, options.to_json(), "{args:?}");
                assert!(!super::excludes_read_otherwise(&options, &saved));
            }
            // What is saved reads back as the same options.
            let read: super::ScanOptions = serde_json::from_str(&saved).unwrap();
            assert_eq!(read, options);
        }
    }

    /// A scan whose options need no dialect (no pattern ending in `/`, no
    /// `--exclude-from` file), here `--exclude build --ignore-from /i`,
    /// still saves beside its options what the next rescan checks it
    /// against: the start of the full read it carries on, the ctimes of its
    /// root's path and the stamp of the file `--ignore-from` names. The
    /// rescan reads back each of them and the same options.
    #[test]
    fn p5_core_20_a_scan_without_an_exclude_dialect_records_what_the_next_rescan_checks() {
        use duscope_core::rescan::{self, Baseline, FileStamp};
        let flags = ["--exclude", "build", "--ignore-from", "/i"];
        let argv = ["duscope", "scan"].iter().chain(&flags).chain(&["/t"]);
        let Some(Verb::Scan(scan)) = Cli::try_parse_from(argv).unwrap().verb else {
            panic!("not scan");
        };
        let options = super::scan_options(&scan.walk, &scan.exclude);
        assert!(!super::may_leave_out_dirs_only(&options), "{options:?}");
        let baseline = Baseline {
            full_read_started_at: Some(1_700_000_000_000_000_000),
            path_ctimes: Some(vec![3, 2, 1]),
            option_files: [(
                "/i".to_owned(),
                FileStamp {
                    dev: 1,
                    ino: 2,
                    ctime: 3,
                },
            )]
            .into_iter()
            .collect(),
            option_file_sha256: std::collections::BTreeMap::new(),
        };
        let mut scanned = scanned(true);
        scanned.baseline = baseline.clone();
        let dir = tempfile::tempdir().unwrap();
        let id = ScanId::new(b"/t", 0, [0; 8]);
        write_index(&scanned, &scan.walk, &scan.exclude, &id, dir.path()).unwrap();
        let index = Index::open(&index_path(dir.path(), &id)).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&index.meta().options).unwrap();
        for key in ["full_read_started_at", "path_ctimes", "option_files"] {
            assert!(saved.get(key).is_some(), "{key}: {saved}");
        }
        assert!(saved.get(super::EXCLUDE_DIALECT.0).is_none(), "{saved}");
        assert_eq!(rescan::baseline(&index), baseline, "{saved}");
        assert_eq!(rescan::options(&index).unwrap().0, options, "{saved}");
    }

    /// `duscope scan --exclude-from FILE /t`, as parsed.
    fn excluding_from(file: &Path) -> crate::cli::ScanArgs {
        let argv = [
            OsStr::new("duscope"),
            OsStr::new("scan"),
            OsStr::new("--exclude-from"),
            file.as_os_str(),
            OsStr::new("/t"),
        ];
        let Some(Verb::Scan(scan)) = Cli::try_parse_from(argv).unwrap().verb else {
            panic!("not scan");
        };
        scan
    }

    /// A saved scan `n` of `scan` under `dir`, started at `started_ns`,
    /// that holds the stamp of each file its options name as the file is
    /// now, and as its bytes `read` (no digest at all when `None`).
    fn saved_holding(
        scan: &crate::cli::ScanArgs,
        dir: &Path,
        n: u8,
        started_ns: i64,
        read: Option<&[u8]>,
    ) -> Index {
        use duscope_core::rescan::{self, Baseline, ScanOptions};
        let options = super::scan_options(&scan.walk, &scan.exclude);
        let mut scanned = scanned(true);
        scanned.started_ns = started_ns;
        scanned.finished_ns = started_ns;
        // The digest of `read` under each name, a descriptor's too, as an
        // earlier build recorded it.
        let mut one: ScanOptions = serde_json::from_str("{}").unwrap();
        one.exclude_files = vec!["/nowhere".to_owned()];
        let digest =
            read.map(|read| rescan::option_file_sha256(&one, |_| Some(read))["/nowhere"].clone());
        scanned.baseline = Baseline {
            option_files: rescan::option_files(&options),
            option_file_sha256: (options.files())
                .filter_map(|(text, _)| Some((text.clone(), digest.clone()?)))
                .collect(),
            ..Baseline::default()
        };
        assert_eq!(scanned.baseline.option_files.len(), 1);
        let id = ScanId::new(b"/t", started_ns, [n; 8]);
        write_index(&scanned, &scan.walk, &scan.exclude, &id, dir).unwrap();
        Index::open(&index_path(dir, &id)).unwrap()
    }

    /// P5-CLI-10: a file of patterns written again within the tick of its
    /// status-change time keeps the stamp a scan took before reading it, but
    /// not the bytes it read: a verb takes the saved scan for its own only
    /// while the file holds those bytes. Each saved scan here holds the
    /// file's own stamp, as a second write in the stamp's tick leaves it.
    #[test]
    fn p5_cli_10_a_file_written_again_within_its_stamps_tick_answers_no_verb() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("patterns.txt");
        std::fs::write(&list, "keep/\n").unwrap();
        let scan = excluding_from(&list);
        let saved = |n: u8, read: Option<&[u8]>| saved_holding(&scan, dir.path(), n, 0, read);
        // Each check a command of its own.
        let usable = |index: &Index| {
            usable_with(
                &scan.walk,
                &scan.exclude,
                index,
                &super::PatternFiles::default(),
            )
        };
        // The scan read `drop/`, then the file was written again in the same
        // tick: its stamp is the one the scan took, its bytes are not.
        assert!(!usable(&saved(0, Some(b"drop/\n"))));
        // A scan of an earlier build, which recorded no bytes, answers none.
        assert!(!usable(&saved(1, None)));
        // The bytes the file holds: the saved scan answers.
        assert!(usable(&saved(2, Some(b"keep/\n"))));
    }

    /// P5-CLI-10: the bytes are compared however long before the scan's
    /// start the file's stamp was taken. On FAT and exFAT the status-change
    /// time is the modification time, so an edit of the same size with its
    /// times put back (`touch -r`) leaves the stamp as the scan took it,
    /// hours later as well as within a tick: each saved scan here started an
    /// hour after the stamp it holds.
    #[test]
    fn p5_cli_10_bytes_are_compared_however_old_the_stamp_is() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("patterns.txt");
        std::fs::write(&list, "keep/\n").unwrap();
        let ctime = duscope_core::rescan::FileStamp::of(&list).unwrap().ctime;
        let started = ctime + 3_600_000_000_000;
        let scan = excluding_from(&list);
        let saved = |n: u8, read: Option<&[u8]>| saved_holding(&scan, dir.path(), n, started, read);
        // Each check a command of its own.
        let usable = |index: &Index| {
            usable_with(
                &scan.walk,
                &scan.exclude,
                index,
                &super::PatternFiles::default(),
            )
        };
        // The scan read `drop/`; the file was edited to `keep/` since, as
        // long, and its times put back.
        assert!(!usable(&saved(0, Some(b"drop/\n"))));
        assert!(!usable(&saved(1, None)));
        assert!(usable(&saved(2, Some(b"keep/\n"))));
    }

    /// P5-CLI-10: a saved scan that holds no digest of a file its options
    /// name answers no verb, and is told so before the file is read: the
    /// verb's scan reads it next. So does one that names a descriptor,
    /// whatever digest it holds (an earlier build's recorded one). On macOS
    /// `/dev/fd/N` opens as descriptor N itself, whose offset a read moves,
    /// so a read here would leave this test's own read of it empty (on
    /// Linux it opens the file again).
    #[test]
    fn p5_cli_10_a_saved_scan_without_digests_is_refused_before_a_read() {
        use std::io::Read as _;
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("patterns.txt");
        std::fs::write(&list, "keep/\n").unwrap();
        let mut held = std::fs::File::open(&list).unwrap();
        let named = PathBuf::from(format!("/dev/fd/{}", held.as_raw_fd()));
        let scan = excluding_from(&named);
        let files = super::PatternFiles::default();
        let unhashed = saved_holding(&scan, dir.path(), 0, 0, None);
        assert!(!usable_with(&scan.walk, &scan.exclude, &unhashed, &files));
        let hashed = saved_holding(&scan, dir.path(), 1, 0, Some(b"keep/\n"));
        assert!(!usable_with(&scan.walk, &scan.exclude, &hashed, &files));
        let mut text = String::new();
        held.read_to_string(&mut text).unwrap();
        assert_eq!(text, "keep/\n", "the check read {}", named.display());
    }

    /// P5-CLI-10: a saved scan's check and the scan run in its place take
    /// a file's bytes from one read: the scan builds its patterns from
    /// what the check read, and records their digest, though the file holds
    /// others by then.
    #[test]
    fn p5_cli_10_a_check_and_the_scan_after_it_read_a_file_once() {
        use duscope_core::rescan;
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("patterns.txt");
        std::fs::write(&list, "drop/\n").unwrap();
        let scan = excluding_from(&list);
        let named = super::scan_options(&scan.walk, &scan.exclude);
        let files = super::PatternFiles::default();
        let checked = super::option_file_sha256(&named, &files);
        std::fs::write(&list, "keep/\n").unwrap();
        let mut reads = 0;
        let (opts, digests) = super::options(
            &scan.walk,
            &scan.exclude,
            None,
            &named,
            &files,
            |file, flag| {
                reads += 1;
                super::read_flag_file(file, flag)
            },
        )
        .unwrap();
        assert_eq!(reads, 0, "the scan read the file again");
        assert_eq!(digests, checked);
        assert_eq!(
            digests,
            rescan::option_file_sha256(&named, |_| Some(b"drop/\n"))
        );
        let mut tree = MemProvider::new("/t");
        tree.file("drop/f", 10).file("keep/f", 10);
        let mut arena = Arena::new(Attrs::Basic);
        walk_with(&tree, Path::new("/t"), &opts, |event| {
            arena.push(event).unwrap();
        })
        .unwrap();
        let (left_out, _) = excluded(&arena, Path::new("/t"), None);
        let left_out: Vec<String> = left_out.into_iter().map(|entry| entry.path).collect();
        assert_eq!(left_out, ["/t/drop"]);
    }

    /// P5-CLI-10: a scan reads each file its options name once, however
    /// many flags name it, builds the walk's patterns from those bytes, and
    /// returns the digests of the same bytes, which the saved scan holds.
    /// Here a file read a second time would give other bytes: `keep/` for
    /// a file of patterns, a table that does not parse for the cache rules.
    #[test]
    fn p5_cli_10_one_read_of_each_file_feeds_its_patterns_and_its_digest() {
        use duscope_core::rescan;
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("list.txt");
        let ignore = dir.path().join("ignore.txt");
        let rules = dir.path().join("caches.toml");
        let first: HashMap<PathBuf, &[u8]> = HashMap::from([
            (list.clone(), &b"drop/\n"[..]),
            (ignore.clone(), &b"gone/\n"[..]),
            (
                rules.clone(),
                &b"[[rule]]\nname = \"cache\"\nmarkers = [\"marker\"]\nregenerable_by = \"unknown\"\n"[..],
            ),
        ]);
        let argv = [
            OsStr::new("duscope"),
            OsStr::new("scan"),
            OsStr::new("--exclude-from"),
            list.as_os_str(),
            OsStr::new("--exclude-from"),
            list.as_os_str(),
            OsStr::new("--ignore-from"),
            ignore.as_os_str(),
            OsStr::new("--exclude-caches"),
            OsStr::new("/t"),
        ];
        let Some(Verb::Scan(mut scan)) = Cli::try_parse_from(argv).unwrap().verb else {
            panic!("not scan");
        };
        scan.walk.caches_extra = Some(rules.clone());
        let named = super::scan_options(&scan.walk, &scan.exclude);
        let mut reads: HashMap<PathBuf, usize> = HashMap::new();
        let files = super::PatternFiles::default();
        let (opts, digests) = super::options(
            &scan.walk,
            &scan.exclude,
            None,
            &named,
            &files,
            |file, _| {
                let count = reads.entry(file.to_owned()).or_default();
                *count += 1;
                Ok(if *count == 1 {
                    first[file].to_vec()
                } else if file == rules {
                    b"[[rule".to_vec()
                } else {
                    b"keep/\n".to_vec()
                })
            },
        )
        .unwrap();
        assert_eq!(
            reads,
            HashMap::from([(list.clone(), 1), (ignore.clone(), 1), (rules.clone(), 1)])
        );
        assert_eq!(
            digests,
            rescan::option_file_sha256(&named, |path| first.get(path).copied())
        );
        assert_eq!(digests.len(), 3, "{digests:?}");
        // The walk leaves out what the first reads held: `cache` by the
        // marker beside it.
        let mut tree = MemProvider::new("/t");
        tree.file("drop/f", 10)
            .file("gone/f", 10)
            .file("keep/f", 10)
            .file("marker", 0)
            .file("cache/f", 10);
        let mut arena = Arena::new(Attrs::Basic);
        walk_with(&tree, Path::new("/t"), &opts, |event| {
            arena.push(event).unwrap();
        })
        .unwrap();
        let (left_out, _) = excluded(&arena, Path::new("/t"), None);
        let mut left_out: Vec<(String, &str)> = left_out
            .into_iter()
            .map(|entry| (entry.path, entry.reason))
            .collect();
        left_out.sort();
        assert_eq!(
            left_out,
            [
                ("/t/cache".to_owned(), "excluded_cache"),
                ("/t/drop".to_owned(), "excluded"),
                ("/t/gone".to_owned(), "excluded"),
            ]
        );
    }

    /// P5-CLI-12B: the viewer's cache rules are of the bytes its command
    /// read the `[caches] extra` table as, whatever the file holds since:
    /// under `--exclude-caches` the scan it ran read them, or the check of
    /// the saved scan it shows. Without the flag no scan reads the table:
    /// the viewer does, once.
    #[test]
    fn p5_cli_12b_the_viewers_cache_rules_are_of_the_bytes_the_scan_read() {
        let env = TestEnv::new();
        let base = env.tmp_dir().canonicalize().unwrap();
        let (root, table) = (base.join("t"), base.join("caches.toml"));
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/f"), b"x").unwrap();
        let hold = |name: &str| fs::write(&table, cache_table(name)).unwrap();
        let index_dir = env.index_dir();
        // `view`, as far as its scan: what it shows, and the command's table.
        let view = |flags: &[&str]| {
            let argv = ["duscope", "view", root.to_str().unwrap()];
            let parsed = Cli::try_parse_from(argv.iter().chain(flags)).unwrap();
            let Some(Verb::View(mut args)) = parsed.verb else {
                panic!("not view");
            };
            args.walk.caches_extra = Some(table.clone());
            let files = super::PatternFiles::default();
            let source = source_reading(&args.walk, &args.index, Some(&index_dir), &files).unwrap();
            (source, files)
        };
        // The rules the viewer shows by: which of the table's names.
        let named = |files: &super::PatternFiles| -> Vec<&str> {
            let rules = super::cache_rules_reading(Some(&table), None, files).unwrap();
            ["first", "second", "third"]
                .into_iter()
                .filter(|name| rules.named(name.as_bytes()).next().is_some())
                .collect()
        };
        hold("first");
        let (first, scan_read) = view(&["--exclude-caches"]);
        assert!(matches!(first, Source::Fresh { save: Some(_), .. }));
        let (second, check_read) = view(&["--exclude-caches"]);
        assert!(matches!(second, Source::Saved { .. }));
        let (_, unread) = view(&["--no-save"]);
        hold("second");
        assert_eq!(named(&scan_read), ["first"], "the scan's bytes");
        assert_eq!(named(&check_read), ["first"], "the check's bytes");
        assert_eq!(named(&unread), ["second"], "read by the viewer");
        hold("third");
        assert_eq!(named(&unread), ["second"], "read again");
    }

    /// A `[caches] extra` table of one rule, for directories named `name`.
    fn cache_table(name: &str) -> String {
        format!(
            "[[rule]]\nname = \"{name}\"\nmarkers = [\"marker\"]\nregenerable_by = \"unknown\"\n"
        )
    }

    /// P5-CLI-12B: a table the viewer cannot use fails it as it fails any
    /// other reader of the table ([`super::cache_rules_at`]), the same way
    /// whether the viewer read the file or its command had.
    #[test]
    fn p5_cli_12b_a_table_the_viewer_cannot_use_fails_as_for_any_reader() {
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("caches.toml");
        let at = Some("config.toml:3");
        let held: [Option<&[u8]>; 4] = [None, Some(b"[[rule"), Some(b"\xff"), Some(b"[other]\n")];
        for bytes in held {
            if let Some(bytes) = bytes {
                fs::write(&table, bytes).unwrap();
            }
            let other = super::cache_rules_at(Some(&table), at).unwrap_err();
            let files = super::PatternFiles::default();
            for who in ["the viewer's own read", "a read before it"] {
                let failure = super::cache_rules_reading(Some(&table), at, &files).unwrap_err();
                assert_eq!(
                    format!("{failure:?}"),
                    format!("{other:?}"),
                    "{bytes:?}, {who}"
                );
            }
        }
    }

    /// P5-CLI-12B: a file root the walk found changed, and that is a file
    /// again by the look that says what stands there, is not said to be a
    /// symbolic link, or gone: only to have changed.
    #[test]
    fn p5_cli_12b_a_file_root_that_is_back_is_said_to_have_changed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("notes.txt");
        fs::write(&root, b"notes").unwrap();
        let held = super::hold_root(&root, &root).unwrap();
        let changed = || {
            let error = duscope_walk::WalkError::RootChanged { path: root.clone() };
            super::walk_failure(&root, held.as_deref(), error)
        };
        let failure = changed();
        assert_eq!(failure.code, "path_changed");
        assert_eq!(failure.exit, Exit::Runtime);
        assert_eq!(
            failure.message,
            format!(
                "{} changed as the scan began; nothing was scanned",
                root.display()
            )
        );
        // Gone at that look, the same hold says so.
        fs::remove_file(&root).unwrap();
        let failure = changed();
        assert!(failure.message.contains("it is gone"), "{failure:?}");
    }

    /// Arms Ctrl-C for a scan, as from a shell; one that armed nothing
    /// (SIGINT inherited ignored, as by a background job) proves nothing.
    fn armed() -> super::Interrupts {
        let armed = super::Interrupts::arm();
        assert!(
            armed.is_armed(),
            "SIGINT is ignored here: the test proves nothing"
        );
        armed
    }

    /// Runs `work` on a thread of its own, failing the test if it has not
    /// returned within a minute: an arm or a stand-down that waits forever
    /// would otherwise hold the whole test binary.
    fn within_a_minute(what: &str, work: impl FnOnce() + Send + 'static) {
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            work();
            let _ = done.send(());
        });
        match finished.recv_timeout(Duration::from_secs(60)) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("{what}: still arming or standing down after a minute")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("{what}: the work panicked"),
        }
    }

    #[test]
    fn p5_walk_15_eight_threads_arming_and_standing_down_never_hang() {
        // Eight threads, as parallel scans in one process do: each arms
        // Ctrl-C for a scan and stands it down, over and over. None may wait
        // on what another armed or stood down.
        within_a_minute("eight threads", || {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    thread::spawn(|| {
                        for _ in 0..2_000 {
                            drop(armed());
                        }
                    })
                })
                .collect();
            for thread in threads {
                thread.join().unwrap();
            }
        });
    }

    #[test]
    fn p5_walk_15_a_stand_down_then_an_arm_at_once_never_hangs() {
        // One thread, as a rescan that falls back to a full scan does: a
        // scan stands down while Ctrl-C is watched for it, and the next one
        // arms at once.
        within_a_minute("a stand-down then an arm", || {
            for _ in 0..1_000 {
                let scan = armed();
                // The walk, long enough for a watcher to wait.
                thread::sleep(Duration::from_micros(200));
                drop(scan);
            }
        });
    }

    /// A scan of `tree`, rooted at `/t`, as [`scanned`] makes one.
    fn scanned_of(tree: &MemProvider) -> Scanned {
        let mut arena = Arena::new(Attrs::Basic);
        let summary = walk_with(tree, Path::new("/t"), &WalkOptions::default(), |event| {
            arena.push(event).unwrap();
        })
        .unwrap();
        let rollup = roll_up(&mut arena);
        Scanned {
            arena,
            rollup,
            summary,
            elapsed: Duration::ZERO,
            root: "/t".into(),
            root_as_given: "/t".into(),
            clones_asked: false,
            started_ns: 0,
            finished_ns: 0,
            parent: None,
            incremental: None,
            volatile: None,
            fallback: None,
            source: "scan",
            full_disk_access_missing: false,
            stop: std::sync::Arc::default(),
            baseline: duscope_core::rescan::Baseline::default(),
        }
    }

    /// A tree where one entry of `x` and one of `x/deep` vanished, and none
    /// under `y`.
    fn vanishing() -> MemProvider {
        /// `ENOENT`, 2 on Linux and macOS alike.
        const ENOENT: i32 = 2;
        let mut tree = MemProvider::new("/t");
        tree.file("x/kept", 10)
            .file("x/gone", 10)
            .unstatable("x/gone", ENOENT)
            .file("x/deep/gone", 10)
            .unstatable("x/deep/gone", ENOENT)
            .file("y/a", 10);
        tree
    }

    /// `scanned` saved under `dir`; then, read at each of `rels`, the count
    /// of its `vanished` warning and of its scan block's `vanished_count`.
    fn vanished_at(
        scanned: &Scanned,
        dir: &Path,
        alter: &str,
        rels: &[&[&[u8]]],
    ) -> Vec<(Option<u64>, u64)> {
        let Some(Verb::Scan(args)) = Cli::try_parse_from(["duscope", "scan", "/t"]).unwrap().verb
        else {
            panic!("not scan");
        };
        let id = ScanId::new(b"/t", 0, [0; 8]);
        write_index(scanned, &args.walk, &[], &id, dir).unwrap();
        let file = index_path(dir, &id);
        if !alter.is_empty() {
            rusqlite::Connection::open(&file)
                .unwrap()
                .execute_batch(alter)
                .unwrap();
        }
        rels.iter()
            .map(|rel| {
                let index = Index::open(&file).unwrap();
                let base = index.lookup(rel.iter().copied()).unwrap();
                let source = Source::Saved {
                    index: Box::new(index),
                    base,
                    unreadable: 0,
                    stale: None,
                };
                let warned = source
                    .warnings(&args.walk)
                    .into_iter()
                    .find(|w| w.code == "vanished")
                    .and_then(|w| w.count);
                let block = source.scan_block(&args.walk, SizeKind::Allocated, None);
                (warned, block.vanished_count)
            })
            .collect()
    }

    #[test]
    fn p5_core_34_vanished_counts_the_path_read() {
        let scanned = scanned_of(&vanishing());
        // A scan run now answers as before: the whole tree is the path.
        let warned = warnings(&scanned)
            .into_iter()
            .find(|w| w.code == "vanished")
            .and_then(|w| w.count);
        assert_eq!(warned, Some(2));
        // Saved, and read at its root, at a path holding an entry that
        // vanished and at one beside them: the warning counts the path's,
        // the scan block the whole scan's. A file holds none: the one beside
        // those that vanished, and the one beside them.
        let dir = tempfile::tempdir().unwrap();
        let read = vanished_at(
            &scanned,
            dir.path(),
            "",
            &[
                &[],
                &[b"x"],
                &[b"x", b"deep"],
                &[b"y"],
                &[b"x", b"kept"],
                &[b"y", b"a"],
            ],
        );
        assert_eq!(
            read,
            [
                (Some(2), 2),
                (Some(2), 2),
                (Some(1), 2),
                (None, 2),
                (None, 2),
                (None, 2)
            ]
        );
    }

    #[test]
    fn p5_core_34_a_saved_scan_keeps_each_folders_vanished_count() {
        let scanned = scanned_of(&vanishing());
        let Some(Verb::Scan(args)) = Cli::try_parse_from(["duscope", "scan", "/t"]).unwrap().verb
        else {
            panic!("not scan");
        };
        let dir = tempfile::tempdir().unwrap();
        let id = ScanId::new(b"/t", 0, [0; 8]);
        write_index(&scanned, &args.walk, &[], &id, dir.path()).unwrap();
        let file = index_path(dir.path(), &id);
        let rows = |file: &Path| {
            let db = rusqlite::Connection::open(file).unwrap();
            let mut stmt = db
                .prepare("SELECT name, vanished FROM dirs WHERE id > 0 ORDER BY id")
                .unwrap();
            let rows: Vec<(Vec<u8>, Option<i64>)> = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            rows
        };
        // Each folder its own count, 0 where nothing vanished.
        assert_eq!(
            rows(&file),
            [
                (b"x".to_vec(), Some(1)),
                (b"deep".to_vec(), Some(1)),
                (b"y".to_vec(), Some(0))
            ]
        );
        let index = Index::open(&file).unwrap();
        let under = |rel: &[&[u8]]| {
            let id = index.lookup(rel.iter().copied()).unwrap();
            index.vanished_under(id, index.node(id).last_id)
        };
        assert_eq!(under(&[]), Some(2));
        assert_eq!(under(&[b"x"]), Some(2));
        assert_eq!(under(&[b"x", b"deep"]), Some(1));
        assert_eq!(under(&[b"y"]), Some(0));
        // A file's range holds no folder, and nothing that vanished.
        assert_eq!(under(&[b"x", b"kept"]), Some(0));
        // An import keeps no count: NULL in every row, none vanished.
        let mut imported = scanned_of(&{
            let mut tree = MemProvider::new("/t");
            tree.file("x/kept", 10);
            tree
        });
        imported.source = "import:ncdu";
        let dir = tempfile::tempdir().unwrap();
        write_index(&imported, &args.walk, &[], &id, dir.path()).unwrap();
        let file = index_path(dir.path(), &id);
        assert_eq!(rows(&file), [(b"x".to_vec(), None)]);
        let index = Index::open(&file).unwrap();
        assert_eq!(index.vanished_under(0, index.node(0).last_id), Some(0));
    }

    /// `tree`, whose root `/t` is on a volume that cannot be read, with a
    /// filesystem mounted at `/t/m`: another device's (`dev` 99), or one on
    /// the root's own device (`dev` `None`), as a bind mount of the root's
    /// filesystem is.
    struct RootVolumeUnread<'a> {
        tree: &'a MemProvider,
        dev: Option<u64>,
    }

    impl duscope_walk::Provider for RootVolumeUnread<'_> {
        fn read_dir(
            &self,
            dir: &duscope_walk::DirHandle,
            opts: &WalkOptions,
            out: &mut Vec<duscope_walk::Entry>,
            errs: &mut Vec<duscope_walk::ScanError>,
        ) -> std::io::Result<()> {
            let start = out.len();
            self.tree.read_dir(dir, opts, out, errs)?;
            let at = dir.path();
            for entry in &mut out[start..] {
                let mount = at == Path::new("/t") && entry.name.as_bytes() == b"m";
                if mount {
                    entry.boundary = duscope_walk::Boundary::Mount;
                }
                if mount || at.starts_with("/t/m") {
                    entry.mnt_id = 99;
                    entry.dev = self.dev.unwrap_or(entry.dev);
                }
            }
            Ok(())
        }

        fn volume(&self, path: &Path) -> std::io::Result<duscope_walk::VolumeInfo> {
            if path == Path::new("/t") {
                return Err(std::io::Error::from_raw_os_error(5));
            }
            let mut volume = self.tree.volume(path)?;
            volume.mount_point = path.to_owned();
            volume.mnt_id = 99;
            volume.dev = self.dev.unwrap_or(volume.dev);
            volume.fs_type = "below".to_owned();
            Ok(volume)
        }

        fn root(&self, path: &Path, opts: &WalkOptions) -> std::io::Result<duscope_walk::Entry> {
            self.tree.root(path, opts)
        }
    }

    #[test]
    fn p5_core_34_fs_type_is_null_when_the_roots_volume_cannot_be_read() {
        let mut tree = MemProvider::new("/t");
        tree.file("a", 10).file("m/b", 10);
        // A mount of another device, entered; one of the root's own device,
        // entered, and not entered under -x.
        for (dev, x) in [(Some(99), false), (None, false), (None, true)] {
            let provider = RootVolumeUnread { tree: &tree, dev };
            let opts = WalkOptions {
                one_file_system: x,
                ..WalkOptions::default()
            };
            let mut arena = Arena::new(Attrs::Basic);
            let summary = walk_with(&provider, Path::new("/t"), &opts, |event| {
                arena.push(event).unwrap();
            })
            .unwrap();
            let rollup = roll_up(&mut arena);
            let mut scanned = scanned_of(&tree);
            scanned.arena = arena;
            scanned.rollup = rollup;
            scanned.summary = summary;
            let case = format!("dev {dev:?}, -x {x}");
            // The walk met the mount, and recorded no volume for the root.
            let met: Vec<&Path> = scanned
                .arena
                .volumes()
                .iter()
                .map(|v| v.mount_point.as_path())
                .collect();
            assert_eq!(met, [Path::new("/t/m")], "{case}");
            let argv: &[&str] = if x {
                &["duscope", "scan", "-x", "/t"]
            } else {
                &["duscope", "scan", "/t"]
            };
            let Some(Verb::Scan(parsed)) = Cli::try_parse_from(argv).unwrap().verb else {
                panic!("not scan");
            };
            let block = scan_block(&scanned, &parsed.walk, SizeKind::Allocated, None);
            assert_eq!(block.fs_type, None, "{case}");
            assert_eq!(block.volumes.len(), 1, "{case}");
            // Saved: no filesystem, nor the sizes of one, for the root.
            let dir = tempfile::tempdir().unwrap();
            let id = ScanId::new(b"/t", 0, [0; 8]);
            write_index(&scanned, &parsed.walk, &[], &id, dir.path()).unwrap();
            let index = Index::open(&index_path(dir.path(), &id)).unwrap();
            assert_eq!(
                (index.meta().volume_total, index.meta().volume_free),
                (0, 0),
                "{case}"
            );
            let saved = Source::Saved {
                index: Box::new(index),
                base: 0,
                unreadable: 0,
                stale: None,
            };
            let block = saved.scan_block(&parsed.walk, SizeKind::Allocated, None);
            assert_eq!(block.fs_type, None, "{case}");
        }
        // The root's volume read, beside the mount: the root's own.
        let provider = RootVolumeUnread {
            tree: &tree,
            dev: None,
        };
        let mut arena = Arena::new(Attrs::Basic);
        walk_with(
            &provider,
            Path::new("/t/m"),
            &WalkOptions::default(),
            |event| {
                arena.push(event).unwrap();
            },
        )
        .unwrap();
        let below = super::root_volume(&arena, Path::new("/t/m")).map(|v| v.fs_type.as_str());
        assert_eq!(below, Some("below"));
        let read = scanned_of(&tree);
        let root = super::root_volume(&read.arena, Path::new("/t")).map(|v| v.fs_type.as_str());
        assert_eq!(root, Some("mem"));
    }

    #[test]
    fn p5_core_34_without_the_folder_column_a_saved_scan_warns_the_whole_scans_count() {
        // A 3.0 file saved before the column: read below its root, the
        // count falls back to the whole scan's, as before the column.
        let scanned = scanned_of(&vanishing());
        let dir = tempfile::tempdir().unwrap();
        let read = vanished_at(
            &scanned,
            dir.path(),
            "ALTER TABLE dirs DROP COLUMN vanished;",
            &[&[], &[b"x", b"deep"], &[b"y"]],
        );
        assert_eq!(read, [(Some(2), 2), (Some(2), 2), (Some(2), 2)]);
        // And so where the file holds NULL throughout the path read.
        let dir = tempfile::tempdir().unwrap();
        let read = vanished_at(
            &scanned,
            dir.path(),
            "UPDATE dirs SET vanished = NULL WHERE name = X'79';",
            &[&[b"y"], &[b"x"]],
        );
        assert_eq!(read, [(Some(2), 2), (Some(2), 2)]);
    }
}
