//! The incremental rescan (P5-CORE-01): a saved scan brought up to date
//! from its volumes' `FSEvents` history instead of a full walk.
//!
//! [`plan`] runs the checks: the platform keeps a history, the tree was
//! last read whole within `--max-age`, the options it would scan with are
//! the ones it was taken with, each volume's history is one a rescan reuses
//! (APFS) and still answers from the scan's mark (its UUID, its event ids,
//! its logging, no lost events), and the directories the history reports
//! are at most 15% of the scan's. A failed check is a [`Fallback`], which
//! `rescan` turns into a full scan, or with `--incremental` into an error.
//! A volume the scan entered below its root that fails one is read whole
//! instead.
//!
//! The history reports a change to a file's contents when the file is
//! closed, not when it is written, so a file that grows while its writer
//! holds it open is in none of its reports (DEV-214). [`plan`] adds the
//! volatile set, read again whatever the history reports: the files a
//! process of the scanning user holds open for writing below the root
//! ([`Provider::open_for_write`], listed before the replay, so a file
//! closed after the list is in it), the saved scan's entries whose `mtime`
//! or `ctime` lies within [`VOLATILE_WINDOW_NS`] before its start or after
//! it, and its sparse files. The directory of each is read again.
//!
//! A replay costs what the volume's history since the mark costs, not what
//! changed below the root: at least about a second (DEV-122), where a warm
//! walk costs about 3.5 µs an entry. So `rescan` with neither `--full` nor
//! `--incremental` ([`Checks::costs`]) takes the walk when it is predicted
//! cheaper, and gives up the replays once they have run, together, twice the
//! saved scan's own duration or [`REPLAY_TIMEOUT`], whichever is less: one
//! deadline for all of them, every entered volume at its root and below
//! (DEV-215). Both are [`Fallback::ReplaySlower`]. `--incremental` gives
//! each replay [`REPLAY_TIMEOUT`] of its own.
//!
//! [`merge`] then walks the saved scan's root with the walk's own options,
//! but reads from disk only the directories it must: the root, every
//! directory the history reports, every one on the way down to them, their
//! subdirectories, every one under a subtree the history says to read
//! whole, and every one the saved scan does not hold or whose times no
//! longer match its row. A directory whose ctime moved where its parent's
//! entries changed is read whole: it may have been renamed away and back,
//! and the history records what changed below it meanwhile under the other
//! path. So is the whole tree where the root, or a directory above it, may
//! have been (two directories next to each other on its path both changed,
//! [`History::path_ctimes`]). Every other directory is listed by its parent, so
//! its own entry is read fresh, and its contents are taken from the saved
//! scan: its subtree's rows, read in id order, replace the walk's empty
//! read. The arena that results is rolled up and written as any scan's is,
//! a complete new index, so hard links and clones are charged again over
//! the whole merged tree.
//!
//! Before the write a sample of the directories taken from the saved scan
//! is read again and compared on `mtime` and `ctime` (the post-check), and
//! every file taken from it that shares its blocks or its inode is read
//! again: a link made, removed or written through elsewhere, or a clone
//! deleted, changes such a file without changing its directory.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use duscope_walk::fsevents::{self, REPLAY_TIMEOUT, Replay};
use duscope_walk::{
    AtimeUpdates, Attrs, Boundary, DirHandle, DirId, Entry, Flags, Flush, FsEventsError,
    FsEventsMark, FullAttrs, Kind, MountPoint, NameRef, Provider, ScanError, ScanEvent, Share,
    Skip, VolumeClass, VolumeInfo, WalkError, WalkOptions, WalkSummary, stamp_dirs,
};
use rusqlite::{Connection, Row, Statement};

use super::{Baseline, ScanOptions};
use crate::CoreError;
use crate::ancestry::Ancestry;
use crate::index::Index;
use crate::index::reader::range::Ids;
use crate::index::reader::{Kept, dir_ids, error_name, long_values, misplaced, name_of};
use crate::index::writer::{EXCLUDED, EXCLUDED_CACHE, FIRMLINK, SKIPPED_CONTAINERS};
use crate::query::{TreeView, kind_name};

/// `--max-age`'s default: a saved scan older than 7 days is scanned whole.
pub const MAX_AGE_NS: i64 = 7 * 24 * 3600 * 1_000_000_000;

/// The share of the saved scan's directories the history may report before
/// a full scan is cheaper: 15%.
const MOST_CHANGED_PERCENT: usize = 15;

/// The most directories where a scan entered one volume for its history to
/// be replayed at each: 64. An honest scan enters a volume once, at the
/// root or at its mount point, or about 20 times for the Data volume where
/// a scan of `/` crosses its firmlinks (19 in `/usr/share/firmlinks`), a
/// disk image mounted inside adding one. Each replay builds its entry
/// point's path, the depth times a name, so a crafted scan whose
/// directories cross between two volumes at every level, each one an entry
/// point, cost the square of its depth before any read (31 s for 40,000
/// levels, a 4 MB file). Counted before any path is built: a volume past
/// it is read whole, and the root's falls back to a full rescan.
const VOLUME_ENTRY_POINTS: usize = 64;

/// The most entry points of all the volumes a scan entered whose histories
/// are replayed: 256, four volumes at the cap, or the root's, the Data
/// volume's 20 and over 200 volumes of one each. A crafted scan that puts
/// every directory of a chain on a volume of its own meets no volume's
/// cap; past this one the rescan falls back before any path is built.
const ENTRY_POINTS: usize = 256;

/// The post-check reads 1% of the directories taken from the saved scan,
/// and at least this many (all of them when there are fewer).
const POST_CHECK_MIN: usize = 1000;

/// What a warm walk costs an entry, in nanoseconds: the M5 Pro's warm T2,
/// for the rule that weighs a replay against the walk (DEV-215).
pub const WALK_NS_PER_ENTRY: u64 = 3_500;

/// The least a replay costs, whatever changed: DEV-122's quiet directory.
pub const REPLAY_FLOOR: Duration = Duration::from_millis(1_100);

/// The rule `rescan` with neither `--full` nor `--incremental` weighs a
/// replay by (DEV-215): the walk is predicted at the saved scan's entries
/// times [`walk_ns_per_entry`](Costs::walk_ns_per_entry), the replay at
/// [`replay_floor`](Costs::replay_floor), and the cheaper one is taken; the
/// replays still running, all of them together, at twice the saved scan's
/// own duration, or at [`REPLAY_TIMEOUT`] where that is less, are given up.
/// A crude rule: both paths are exact, and it changes the cost alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Costs {
    /// What a warm walk costs an entry, in nanoseconds.
    pub walk_ns_per_entry: u64,
    /// The least a replay costs.
    pub replay_floor: Duration,
}

impl Default for Costs {
    fn default() -> Costs {
        Costs {
            walk_ns_per_entry: WALK_NS_PER_ENTRY,
            replay_floor: REPLAY_FLOOR,
        }
    }
}

/// An entry of the saved scan whose `mtime` or `ctime` lies within this
/// long before the scan's start, or after it, is volatile: it may be a file
/// still being written, which the history reports only once it is closed,
/// and its directory is read again (DEV-214). 4 hours (DEV-227), provisional
/// until the nightly's rescan figures (P5-BENCH-04) show what it costs: on
/// the fixture tree 24 hours read ten times the directories a rescan reads
/// without the window.
const VOLATILE_WINDOW_NS: i64 = 4 * 3600 * 1_000_000_000;

/// An entry whose times lie within this long before a scan's start, or
/// after it, is unsettled: a filesystem may still be settling its size, so
/// no later rescan takes its row on trust, whatever [`VOLATILE_WINDOW_NS`]
/// is (DEV-214). 5 seconds.
const UNSETTLED_WINDOW_NS: i64 = 5 * 1_000_000_000;

/// Why a rescan read the whole tree: the scan block's `fallback_reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fallback {
    /// The saved scan is older than `--max-age`.
    IndexTooOld,
    /// A volume's history is not the one the scan recorded: another device,
    /// another `FSEvents` database, or none recorded.
    VolumeChanged,
    /// The history no longer reaches back to the scan, or cannot narrow it.
    HistoryGone,
    /// `FSEvents` logging is off on the volume (`.fseventsd/no_log`), or the
    /// volume is one whose history is never reused (a network, FAT, exFAT or
    /// HFS+ volume).
    FseventsDisabled,
    /// The options the rescan would scan with are not the scan's.
    OptionsChanged,
    /// The history reports more than 15% of the scan's directories.
    TooManyChanges,
    /// `FSEvents` dropped events since the scan.
    EventsDropped,
    /// A directory or file read again differs from what the history says.
    PostCheckFailed,
    /// The walk is predicted cheaper than the replay, or the replays ran
    /// past the time they share: twice the saved scan's own duration, at
    /// most [`REPLAY_TIMEOUT`] ([`Costs`]).
    ReplaySlower,
}

impl Fallback {
    /// Every reason, in the order the conventions list them.
    pub const ALL: [Fallback; 9] = [
        Fallback::IndexTooOld,
        Fallback::VolumeChanged,
        Fallback::HistoryGone,
        Fallback::FseventsDisabled,
        Fallback::OptionsChanged,
        Fallback::TooManyChanges,
        Fallback::EventsDropped,
        Fallback::PostCheckFailed,
        Fallback::ReplaySlower,
    ];

    /// The `fallback_reason` value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Fallback::IndexTooOld => "index_too_old",
            Fallback::VolumeChanged => "volume_changed",
            Fallback::HistoryGone => "history_gone",
            Fallback::FseventsDisabled => "fsevents_disabled",
            Fallback::OptionsChanged => "options_changed",
            Fallback::TooManyChanges => "too_many_changes",
            Fallback::EventsDropped => "events_dropped",
            Fallback::PostCheckFailed => "post_check_failed",
            Fallback::ReplaySlower => "replay_slower",
        }
    }

    /// The reason in words, for people: `options changed`.
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Fallback::IndexTooOld => "index too old",
            Fallback::VolumeChanged => "volume changed",
            Fallback::HistoryGone => "history gone",
            Fallback::FseventsDisabled => "FSEvents disabled",
            Fallback::OptionsChanged => "options changed",
            Fallback::TooManyChanges => "too many changes",
            Fallback::EventsDropped => "events dropped",
            Fallback::PostCheckFailed => "post-check failed",
            Fallback::ReplaySlower => "replay slower",
        }
    }
}

impl From<fsevents::Fallback> for Fallback {
    fn from(reason: fsevents::Fallback) -> Fallback {
        match reason {
            fsevents::Fallback::VolumeChanged => Fallback::VolumeChanged,
            fsevents::Fallback::HistoryGone => Fallback::HistoryGone,
            fsevents::Fallback::FseventsDisabled => Fallback::FseventsDisabled,
            fsevents::Fallback::EventsDropped => Fallback::EventsDropped,
        }
    }
}

/// Why the incremental path stopped.
#[derive(Debug)]
pub enum Stop {
    /// The platform keeps no change history (Linux): every rescan is a full
    /// one, which is no failed check.
    NoHistory,
    /// A check failed: the reason, and what failed, in a sentence.
    Fallback(Fallback, String),
    /// The walk failed, as a full scan's would.
    Walk(WalkError),
    /// The saved scan could not be read.
    Index(CoreError),
}

impl Stop {
    fn fallback(reason: Fallback, detail: impl Into<String>) -> Stop {
        Stop::Fallback(reason, detail.into())
    }
}

/// Where the volumes' change history comes from: `FSEvents` ([`FsEvents`]),
/// or a script in the tests.
pub trait History {
    /// The latest event id, sampled before any replay; `None` where the
    /// platform keeps no history.
    fn now(&self) -> Option<u64>;
    /// What changed on the volume on `dev` below `under` since `mark`, read
    /// for at most `limit`: a replay that has not reached the history's end
    /// by then says so ([`Replay::history_done`]).
    ///
    /// # Errors
    ///
    /// The history cannot be read from `mark` ([`FsEventsError::fallback`]
    /// says why).
    fn replay(
        &self,
        dev: u64,
        mark: &FsEventsMark,
        under: &Path,
        limit: Duration,
    ) -> Result<Replay, FsEventsError>;
    /// The mark of the volume on `dev` at the event id `now`, for the new
    /// scan's `scan_volumes`.
    fn mark(&self, dev: u64, now: u64) -> Option<FsEventsMark>;
    /// Whether the history of a volume of type `fs_type` may stand in for
    /// reading it again.
    fn reusable(&self, fs_type: &str) -> bool;
    /// The status-change times of the directory `dir` and of each directory
    /// above it up to its volume's root, `dir` first
    /// ([`fsevents::path_ctimes`]); `None` where they cannot be read, as in a
    /// scripted history.
    fn path_ctimes(&self, dir: &Path) -> Option<Vec<i64>> {
        let _ = dir;
        None
    }
}

/// The system's `FSEvents` history.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsEvents;

impl History for FsEvents {
    fn now(&self) -> Option<u64> {
        fsevents::current_event_id()
    }

    fn replay(
        &self,
        dev: u64,
        mark: &FsEventsMark,
        under: &Path,
        limit: Duration,
    ) -> Result<Replay, FsEventsError> {
        fsevents::replay(dev, mark, under, limit)
    }

    fn mark(&self, dev: u64, now: u64) -> Option<FsEventsMark> {
        fsevents::mark(dev, now)
    }

    fn reusable(&self, fs_type: &str) -> bool {
        fsevents::reusable(fs_type) && fsevents::exact_times(fs_type)
    }

    fn path_ctimes(&self, dir: &Path) -> Option<Vec<i64>> {
        fsevents::path_ctimes(dir)
    }
}

/// What the checks measure against.
#[derive(Debug, Clone, Copy)]
pub struct Checks<'a> {
    /// Now, Unix nanoseconds, on the clock the scans are timed on.
    pub now_ns: i64,
    /// `--max-age`: how old the saved scan may be.
    pub max_age_ns: i64,
    /// This duscope's version: a scan another one wrote may have read its
    /// tree otherwise.
    pub tool_version: &'a str,
    /// The rule that takes the walk where it is predicted cheaper than the
    /// replay, for `rescan` with neither `--full` nor `--incremental`;
    /// `None` replays whatever it costs (`--incremental`).
    pub costs: Option<Costs>,
}

/// An incremental rescan, its checks passed: the saved tree, what its
/// history reports changed in it, and the volatile set.
#[derive(Debug)]
pub struct Plan {
    root: PathBuf,
    /// The event id sampled before the replays, which the new scan's marks
    /// carry: a change after it is the next rescan's.
    event_id: u64,
    saved: Saved,
    changes: Changes,
    reported: usize,
    volatile: usize,
    /// When the saved scan's tree was last read whole.
    full_read: i64,
    /// The root's path's status-change times, read before `event_id` was
    /// sampled ([`History::path_ctimes`]), for the new scan to record.
    path_ctimes: Option<Vec<i64>>,
}

impl Plan {
    /// The directories the history reports, a subtree to read whole counted
    /// as its directories.
    #[must_use]
    pub fn reported(&self) -> usize {
        self.reported
    }

    /// The saved scan's directories.
    #[must_use]
    pub fn saved_dirs(&self) -> usize {
        self.saved.dirs.len()
    }

    /// The entries of the volatile set, each counted once: the files held
    /// open for writing in directories the saved scan read, and its entries
    /// with recent times or flagged sparse (`volatile_count`).
    #[must_use]
    pub fn volatile(&self) -> usize {
        self.volatile
    }

    /// When the last read of the whole tree started, for the new scan to
    /// record (`full_read_started_at`): the saved scan's, or `None` where
    /// this rescan reads the whole tree itself, whose own start it is.
    #[must_use]
    pub fn full_read_started_at(&self) -> Option<i64> {
        (!self.changes.whole).then_some(self.full_read)
    }

    /// The root's path's status-change times, read before the history's
    /// event id was sampled, for the new scan to record (`path_ctimes`): a
    /// directory renamed after them is in the history the next rescan
    /// replays.
    #[must_use]
    pub fn path_ctimes(&self) -> Option<&[i64]> {
        self.path_ctimes.as_deref()
    }
}

/// Runs the checks of an incremental rescan of `index`'s scan, and finds
/// its volatile set, asking `provider`, the one the rescan walks with, for
/// the files held open for writing.
///
/// # Errors
///
/// [`Stop::NoHistory`] where the platform keeps none, [`Stop::Fallback`]
/// for a failed check, [`Stop::Index`] when the saved scan cannot be read.
pub fn plan(
    index: &Index,
    checks: &Checks<'_>,
    history: &dyn History,
    provider: &dyn Provider,
) -> Result<Plan, Stop> {
    let root = index.root_path().to_owned();
    // Read before the event id is sampled, for the new scan: a directory on
    // the path renamed after them is in the history the next rescan
    // replays.
    let path_ctimes = history.path_ctimes(&root);
    // Sampled before any replay: whatever changes after it is the next
    // rescan's to read.
    let Some(event_id) = history.now() else {
        return Err(Stop::NoHistory);
    };
    let meta = index.meta();
    let baseline = super::baseline(index);
    // An incremental rescan takes what it does not read from its saved
    // scan, which may be one too: --max-age bounds the time since the tree
    // was last read whole, not since the last rescan.
    let full_read = baseline.full_read_started_at.unwrap_or(meta.started_at);
    let age = checks.now_ns.saturating_sub(full_read);
    if age > checks.max_age_ns {
        let detail = if full_read == meta.started_at {
            format!(
                "saved scan {} is {} old, older than --max-age {}",
                meta.scan_id,
                days(age),
                days(checks.max_age_ns)
            )
        } else {
            format!(
                "saved scan {} is a rescan of a tree last read whole {} ago, longer than \
                 --max-age {}",
                meta.scan_id,
                days(age),
                days(checks.max_age_ns)
            )
        };
        return Err(Stop::fallback(Fallback::IndexTooOld, detail));
    }
    let (options, attrs) = super::options(index).map_err(Stop::Index)?;
    // FSEvents records no reads, so an incremental rescan keeps the access
    // times the saved scan read for what it takes from it. Under `--attrs
    // full` a saved scan that was itself incremental may hold access times
    // older than its own age; it is read whole, so they are never older than
    // --max-age (DEV-142).
    if attrs == Attrs::Full && meta.incremental {
        return Err(Stop::fallback(
            Fallback::IndexTooOld,
            format!(
                "saved scan {} is itself an incremental rescan: under --attrs full, the access \
                 times it took from its own saved scan may be older than --max-age {}",
                meta.scan_id,
                days(checks.max_age_ns)
            ),
        ));
    }
    options_unchanged(index, &options, &baseline, checks)?;
    let saved = Saved::load(index).map_err(Stop::Index)?;
    // A root whose history can never be replayed says so before a replay is
    // weighed against the walk.
    if let Some(volume) = saved.root_volume() {
        replayable(volume, history).map_err(|(reason, detail)| Stop::fallback(reason, detail))?;
    }
    // After the checks above, which a walk would face too: this one is of
    // cost alone.
    let limit = match checks.costs {
        Some(costs) => replay_limit(index, costs)?,
        None => REPLAY_TIMEOUT,
    };
    // Listed before the replay: a file closed after this is in it.
    let open = provider.open_for_write(&root);
    let mut changes = Changes::default();
    replay(
        &saved,
        &root,
        history,
        limit,
        checks.costs.is_some(),
        &mut changes,
    )?;
    // A directory renamed away and back moves its own ctime and its
    // parent's, and what changed below it meanwhile is recorded under the
    // other path, beside the root's: where two directories next to each
    // other on the path from the volume's root to the root both moved since
    // the scan read their times, the root or a directory above it may have
    // been, and the whole tree is read. Read after the replays, so that a
    // rename they report is in place; a scan that recorded no times is not
    // checked here (the replay's own check of the root stands).
    if !changes.whole
        && let Some(saved_path) = baseline.path_ctimes.as_deref()
        && let Some(moved) = path_moved(saved_path, history.path_ctimes(&root).as_deref())
    {
        log::info!(
            "{}: read whole: {moved}: one of them may have been renamed away and back",
            root.display()
        );
        changes.whole = true;
    }
    if !changes.whole {
        mounts_now(provider, &saved, &root, &mut changes)?;
    }
    let reported = changes.count(&saved);
    let total = saved.dirs.len().max(1);
    if reported.saturating_mul(100) > total.saturating_mul(MOST_CHANGED_PERCENT) {
        return Err(Stop::fallback(
            Fallback::TooManyChanges,
            format!(
                "{reported} of the saved scan's {total} directories changed, more than \
                 {MOST_CHANGED_PERCENT}%"
            ),
        ));
    }
    let (dirs, volatile) = volatile(index, &saved, &root, &open).map_err(Stop::Index)?;
    changes.volatile = dirs;
    changes.close(&saved);
    Ok(Plan {
        root,
        event_id,
        saved,
        changes,
        reported,
        volatile,
        full_read,
        path_ctimes,
    })
}

/// The volatile set of `index`'s scan, `saved`, rooted at `root`, with the
/// files `open` for writing: the saved directories that hold its entries,
/// by id, and the entries, counted once each. An open file counts only in a
/// directory the saved scan read; any other directory, new or not entered,
/// is read again or left out whatever this says. The rows read hold no
/// more than the file does (`Kept`), each name no more than `NAME_BYTES`.
/// No directory's path is built, here or in `Changes::above_saved`, so a
/// branch with volatile entries at every level holds its depth in ids, not
/// the square of it in names.
fn volatile(
    index: &Index,
    saved: &Saved,
    root: &Path,
    open: &[PathBuf],
) -> Result<(HashSet<u32>, usize), CoreError> {
    let mut entries: HashSet<(u32, Vec<u8>)> = HashSet::new();
    for path in open {
        let Some(rel) = relative(root, path) else {
            continue;
        };
        let (parent, name) = match rel.iter().rposition(|&c| c == b'/') {
            Some(slash) => (&rel[..slash], &rel[slash + 1..]),
            None => (&b""[..], &rel[..]),
        };
        if let Some(dir) = saved.at(parent).filter(|dir| saved.entered(dir)) {
            entries.insert((dir.id, name.to_vec()));
        }
    }
    let since = index
        .meta()
        .started_at
        .saturating_sub(VOLATILE_WINDOW_NS.max(UNSETTLED_WINDOW_NS));
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    let mut kept = index.kept("the recent files and dirs");
    let mut stmt = index
        .db()
        .prepare(
            "SELECT 0, id, parent_id, name FROM files WHERE mtime >= ?1 OR ctime >= ?1 \
             OR (flags & ?2) != 0 \
             UNION ALL SELECT 1, id, parent_id, name FROM dirs \
             WHERE parent_id IS NOT NULL AND (mtime >= ?1 OR ctime >= ?1)",
        )
        .map_err(corrupt)?;
    let rows = stmt
        .query_map(rusqlite::params![since, Flags::SPARSE.bits()], |row| {
            let table = if row.get::<_, i64>(0)? == 1 {
                "dirs"
            } else {
                "files"
            };
            let name = name_of(table, row.get(1)?, row.get(3)?)?;
            kept.row(name.len())?;
            Ok((row.get::<_, u32>(2)?, name))
        })
        .map_err(corrupt)?;
    for row in rows {
        entries.insert(row.map_err(corrupt)?);
    }
    let dirs = entries
        .iter()
        .map(|(dir, _)| *dir)
        .filter(|&id| saved.dir(id).is_some())
        .collect();
    Ok((dirs, entries.len()))
}

/// The mark `volume`'s history is replayed from, or why the saved scan
/// alone says it cannot be: a volume whose history a rescan never reuses,
/// or one the scan recorded no history for.
fn replayable<'a>(
    volume: &'a SavedVolume,
    history: &dyn History,
) -> Result<&'a FsEventsMark, (Fallback, String)> {
    if !history.reusable(&volume.fs_type) {
        return Err((
            Fallback::FseventsDisabled,
            format!(
                "the volume at {} is {}, whose FSEvents history a rescan never reuses",
                String::from_utf8_lossy(&volume.mount_point),
                volume.fs_type
            ),
        ));
    }
    volume.mark.as_ref().ok_or_else(|| {
        (
            Fallback::VolumeChanged,
            format!(
                "the saved scan recorded no FSEvents history for the volume at {}",
                String::from_utf8_lossy(&volume.mount_point)
            ),
        )
    })
}

/// How long the replays of `index`'s scan may run under `costs`, all of
/// them together: none, [`Fallback::ReplaySlower`], when a walk of its
/// entries is predicted cheaper than the replay's floor; else twice the
/// scan's own duration, at most [`REPLAY_TIMEOUT`].
fn replay_limit(index: &Index, costs: Costs) -> Result<Duration, Stop> {
    let entries = u64::from(index.len());
    let walk = Duration::from_nanos(entries.saturating_mul(costs.walk_ns_per_entry));
    if walk < costs.replay_floor {
        return Err(Stop::fallback(
            Fallback::ReplaySlower,
            format!(
                "a walk of the saved scan's {entries} entries, about {:.2} s, is predicted \
                 cheaper than a replay of the FSEvents history, at least {:.1} s",
                walk.as_secs_f64(),
                costs.replay_floor.as_secs_f64()
            ),
        ));
    }
    let meta = index.meta();
    let took = u64::try_from(meta.finished_at.saturating_sub(meta.started_at)).unwrap_or(0);
    Ok(REPLAY_TIMEOUT.min(Duration::from_nanos(took.saturating_mul(2))))
}

/// A duration in days, for a message.
#[allow(clippy::cast_precision_loss)]
fn days(ns: i64) -> String {
    format!("{:.1} days", ns as f64 / 86_400e9)
}

/// The options check: the scan was written by this duscope, takes no link
/// out of its root, and the files its options name are the ones it read,
/// unchanged: each has the device, inode and status-change time `baseline`
/// recorded before the scan read it. A file replaced by another, older
/// one, or written and given its old modification time back, has another
/// inode or a later status-change time.
fn options_unchanged(
    index: &Index,
    options: &ScanOptions,
    baseline: &Baseline,
    checks: &Checks<'_>,
) -> Result<(), Stop> {
    let meta = index.meta();
    if meta.tool_version != checks.tool_version {
        return Err(Stop::fallback(
            Fallback::OptionsChanged,
            format!(
                "saved scan {} was taken by duscope {}, not {}",
                meta.scan_id, meta.tool_version, checks.tool_version
            ),
        ));
    }
    // A scan that followed links read directories outside its root, and
    // read some inside it twice, under the link's name: the history of the
    // root speaks for neither.
    if options.follow_symlinks {
        return Err(Stop::fallback(
            Fallback::HistoryGone,
            "a scan that followed symbolic links read directories its root's history does not \
             cover",
        ));
    }
    if let Some(file) = super::changed_file(options, baseline) {
        return Err(Stop::fallback(
            Fallback::OptionsChanged,
            format!("{file}, which the scan's options name, changed since the scan"),
        ));
    }
    Ok(())
}

/// Replays each entered volume's history, at the root and at each
/// directory where the scan entered the volume below it, into `changes`:
/// where `shared`, under the cost rule, all of them within `limit` in all,
/// one deadline whatever `limit` is (DEV-215), else (`--incremental`) each
/// within [`REPLAY_TIMEOUT`]. A volume entered below the root whose history
/// cannot be read is read again whole; the root's volume without one fails
/// the check.
fn replay(
    saved: &Saved,
    root: &Path,
    history: &dyn History,
    limit: Duration,
    shared: bool,
    changes: &mut Changes,
) -> Result<(), Stop> {
    // Under the cost rule a replay that runs out of the time the replays
    // share means the walk was cheaper; under `--incremental`, out of its
    // REPLAY_TIMEOUT, a history that cannot be read in time.
    let deadline = Instant::now() + limit;
    let points = saved.entry_points();
    let volumes = entered_points(saved, &points)?;
    for (volume, ids) in volumes {
        if ids.len() > VOLUME_ENTRY_POINTS {
            // Below the root (`entered_points`): every place the scan
            // entered the volume is read whole, by its id; no path is built.
            log::info!(
                "the volume at {}: read whole: the scan entered it at {} directories, more \
                 than the {VOLUME_ENTRY_POINTS} its history is replayed at",
                String::from_utf8_lossy(&volume.mount_point),
                ids.len()
            );
            changes.deep_saved.extend(ids.iter().copied());
            continue;
        }
        for point in ids.iter().filter_map(|&id| saved.dir(id)) {
            let at_root = point.id == 0;
            // One path at a time: an entry point's path is built for its
            // replay alone, never kept.
            let under = absolute(root, &saved.rel(point));
            let read_whole = |changes: &mut Changes, reason: Fallback, detail: String| {
                if at_root {
                    Err(Stop::fallback(reason, detail))
                } else {
                    log::info!("{}: read whole: {detail}", under.display());
                    changes.deep_saved.insert(point.id);
                    Ok(())
                }
            };
            let mark = match replayable(volume, history) {
                Ok(mark) => mark,
                Err((reason, detail)) => {
                    read_whole(changes, reason, detail)?;
                    continue;
                }
            };
            let left = if shared {
                deadline.saturating_duration_since(Instant::now())
            } else {
                REPLAY_TIMEOUT
            };
            let replayed = match history.replay(volume.dev, mark, &under, left) {
                Ok(replayed) => replayed,
                Err(e) => {
                    let reason = e.fallback().map_or(Fallback::VolumeChanged, Fallback::from);
                    read_whole(changes, reason, e.to_string())?;
                    continue;
                }
            };
            if let Some((reason, detail)) = lost(&replayed, &under, shared.then_some(limit)) {
                read_whole(changes, reason, detail)?;
                continue;
            }
            for dir in &replayed.dirs {
                if let Some(rel) = relative(root, dir) {
                    changes.changed.insert(rel);
                }
            }
            for dir in &replayed.must_scan_subdirs {
                if let Some(rel) = relative(root, dir) {
                    changes.deep.insert(rel);
                }
            }
            // A change above the directory can be the directory itself
            // renamed, removed or replaced, which nothing below it records
            // (DEV-122): it must still be the directory the scan read. Where
            // the history reports its own entries changed, its ctime moved
            // with them, and the walk reads it; whether it was also renamed
            // away and back meanwhile, which moves its parent's ctime too, is
            // `plan`'s check of the root's path to tell. The history reports
            // a change above it whenever the chunk it replays holds one,
            // however old, so that alone does not make the tree be read.
            if replayed.ancestors_changed && !replayed.dirs.contains(&under) {
                let same = stamp(&under).is_some_and(|(_, ctime)| ctime == point.ctime);
                if !same {
                    read_whole(
                        changes,
                        Fallback::PostCheckFailed,
                        format!(
                            "{} is not the directory the scan read: a directory above it changed, \
                             and its ctime is not the scan's",
                            under.display()
                        ),
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Each volume the scan entered, once, in the scan's order, with its entry
/// points (`points`, [`Saved::entry_points`]), counted before any path is
/// built: [`Stop::Fallback`] where the root's volume has more than
/// [`VOLUME_ENTRY_POINTS`], or the volumes within it have more than
/// [`ENTRY_POINTS`] in all; the history cannot narrow such a rescan. A
/// volume below the root past its cap stays, to be read whole. A device
/// the saved scan records twice (never on macOS, whose mount ids are
/// devices) is replayed once.
fn entered_points<'a>(
    saved: &'a Saved,
    points: &'a HashMap<u64, Vec<u32>>,
) -> Result<Vec<(&'a SavedVolume, &'a [u32])>, Stop> {
    let root_dev = saved.dirs.first().map(|root| root.dev);
    let mut seen = HashSet::new();
    let mut volumes = Vec::new();
    let mut replayed = 0usize;
    for volume in saved.volumes.iter().filter(|v| v.entered) {
        if !seen.insert(volume.dev) {
            continue;
        }
        let ids = points.get(&volume.dev).map_or(&[][..], Vec::as_slice);
        if ids.len() > VOLUME_ENTRY_POINTS {
            if root_dev == Some(volume.dev) {
                return Err(Stop::fallback(
                    Fallback::HistoryGone,
                    format!(
                        "the scan entered the volume at {}, its root's, at {} directories, more \
                         than the {VOLUME_ENTRY_POINTS} its history is replayed at: the history \
                         cannot narrow the rescan",
                        String::from_utf8_lossy(&volume.mount_point),
                        ids.len()
                    ),
                ));
            }
        } else {
            replayed += ids.len();
        }
        volumes.push((volume, ids));
    }
    if replayed > ENTRY_POINTS {
        return Err(Stop::fallback(
            Fallback::HistoryGone,
            format!(
                "the scan entered its volumes at {replayed} directories, more than the \
                 {ENTRY_POINTS} their histories are replayed at: the history cannot narrow the \
                 rescan"
            ),
        ));
    }
    Ok(volumes)
}

/// Why `replayed`, the replay below `under`, cannot stand in for reading
/// it, and what failed, in a sentence; `None` when it can. `bound` is the
/// time the cost rule gives the replays in all, when it set one: a replay
/// that ran out of it is slower than the walk rather than lost.
fn lost(replayed: &Replay, under: &Path, bound: Option<Duration>) -> Option<(Fallback, String)> {
    if replayed.dropped {
        return Some((
            Fallback::EventsDropped,
            "FSEvents dropped events since the scan".to_owned(),
        ));
    }
    if let Some(limit) = bound.filter(|_| !replayed.history_done && !replayed.ids_wrapped) {
        return Some((
            Fallback::ReplaySlower,
            format!(
                "the FSEvents history did not reach its end within the {:.1} s a rescan's \
                 replays have in all, twice the saved scan's own duration and {} s at most, \
                 past which the walk is taken",
                limit.as_secs_f64(),
                REPLAY_TIMEOUT.as_secs()
            ),
        ));
    }
    if replayed.ids_wrapped
        || !replayed.history_done
        || replayed.must_scan_subdirs.iter().any(|dir| dir == under)
    {
        let detail = if replayed.history_done {
            format!(
                "the FSEvents history cannot narrow the rescan of {}",
                under.display()
            )
        } else {
            format!(
                "the FSEvents history did not reach its end within {} s",
                REPLAY_TIMEOUT.as_secs()
            )
        };
        return Some((Fallback::HistoryGone, detail));
    }
    None
}

/// Mounting a volume, or unmounting one, changes no directory of the volume
/// that holds the mount point: the history reports nothing, and the mount
/// point's parent, its times unchanged, would be taken from the saved scan
/// with what the scan found there. The mount table, read once through
/// `provider`, shows where the saved scan cannot speak for what is mounted
/// now ([`mounted`]). A provider that reads no table leaves the history
/// alone; one whose table cannot be read stops the plan, as a history that
/// cannot be read does.
fn mounts_now(
    provider: &dyn Provider,
    saved: &Saved,
    root: &Path,
    changes: &mut Changes,
) -> Result<(), Stop> {
    match provider.mounts(root) {
        Ok(mounts) => {
            mounted(saved, root, &mounts, changes);
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(()),
        Err(e) => Err(Stop::fallback(
            Fallback::HistoryGone,
            format!("the mount table cannot be read, so the history cannot narrow the rescan: {e}"),
        )),
    }
}

/// Marks for reading what the mount table, `mounts`, shows the saved scan
/// cannot speak for below `root`, as a full walk would read it now:
///
/// - each mount point whose parent the scan read, unless the scan held it
///   as the boundary of a volume on the device mounted there now, read
///   without error (entered or not: the options are unchanged, and the walk
///   decides the same way): the scan holds it as an ordinary directory
///   (mounted on since, or a bind mount of the same filesystem, whose
///   device does not change), on another device, unread, or not at all; or
///   the table lists a stack of mounts there, of which only the top one is
///   seen and the table does not say which. The point is read whole, by its
///   path, and its parent with it, whose listing finds the boundary as a
///   full walk's does, entering the volume or not by the walk's rules. A
///   mount below a directory the scan did not read is reached as that
///   directory is, or not at all;
/// - each place below the root where the scan crossed onto a mount
///   ([`Saved::mount_point`]), unless the table lists the device it crossed
///   onto mounted at that place now and the scan entered that volume. It is
///   read whole, by its id, so the directory a volume covered is read as it
///   is now: the volume unmounted there since, whether or not it is still
///   mounted elsewhere, or a bind mount of the root's own filesystem gone.
///   A volume the scan did not enter is read there again whatever the table
///   says, which costs its parent's listing: no history is replayed at it,
///   and the table cannot tell it from another volume given its device
///   number since. One the scan entered is the same where its history
///   answers from the scan's mark, a check the replay makes.
///
/// The table lists a handful of mounts; the places where the scan crossed
/// onto one are found in one pass over the saved directories, and no path
/// is built for them.
fn mounted(saved: &Saved, root: &Path, mounts: &[MountPoint], changes: &mut Changes) {
    let mut points: HashMap<Vec<u8>, Vec<u64>> = HashMap::new();
    for mount in mounts {
        if let Some(rel) = relative(root, &mount.path).filter(|rel| !rel.is_empty()) {
            points.entry(rel).or_default().push(mount.dev);
        }
    }
    // The devices mounted now at each saved directory the table names.
    let mut listed: HashMap<u32, Vec<u64>> = HashMap::new();
    for (rel, devs) in points {
        if let Some(dir) = saved.at(&rel) {
            listed.insert(dir.id, devs.clone());
        }
        let (parent, name) = match rel.iter().rposition(|&c| c == b'/') {
            Some(slash) => (&rel[..slash], &rel[slash + 1..]),
            None => (&b""[..], &rel[..]),
        };
        let Some(parent) = saved.at(parent).filter(|dir| saved.entered(dir)) else {
            continue;
        };
        let held = saved.child(parent.id, name).is_some_and(|dir| {
            saved.crossing(dir) && dir.errors.is_none() && devs.iter().all(|&dev| dev == dir.dev)
        });
        if !held {
            log::info!(
                "{}: read whole: the saved scan did not hold the volume mounted there now",
                absolute(root, &rel).display()
            );
            changes.deep.insert(rel);
        }
    }
    let mut points = 0usize;
    for dir in saved.dirs.iter().filter(|dir| saved.mount_point(dir)) {
        let here = listed
            .get(&dir.id)
            .is_some_and(|devs| devs.contains(&dir.dev));
        let entered = saved.volume(dir.dev).is_some_and(|volume| volume.entered);
        if !(here && entered) {
            changes.deep_saved.insert(dir.id);
            points += 1;
        }
    }
    if points > 0 {
        log::info!(
            "read whole: {points} directories where the saved scan crossed onto a volume that is \
             no longer mounted there, or that it did not enter"
        );
    }
}

/// Where two directories next to each other on the root's path both moved
/// since the scan: `saved` holds their ctimes as the scan read them, `now`
/// as they are, the root first. Words for the pair, or `None` where no two
/// did; times that cannot be read now, or a path of another length, count
/// as moved.
fn path_moved(saved: &[i64], now: Option<&[i64]>) -> Option<String> {
    let Some(now) = now.filter(|now| now.len() == saved.len()) else {
        return Some("its path's times cannot be compared with the scan's".to_owned());
    };
    let moved: Vec<bool> = saved.iter().zip(now).map(|(a, b)| a != b).collect();
    let below = moved.windows(2).position(|pair| pair[0] && pair[1])?;
    Some(match below {
        0 => "it and its parent both changed since the scan".to_owned(),
        _ => format!(
            "the directories {} and {} levels above it both changed since the scan",
            below + 1,
            below
        ),
    })
}

/// The modification and status-change times of the directory at `path`,
/// read as the walk reads them; `None` when it cannot be read.
fn stamp(path: &Path) -> Option<(i64, i64)> {
    let stamped = stamp_dirs(std::iter::once(path), false).pop()?.ok()?;
    Some((stamped.mtime_ns, stamped.ctime_ns))
}

/// `path` below `root`, as the bytes after `root/`; empty for `root`
/// itself, `None` outside it.
fn relative(root: &Path, path: &Path) -> Option<Vec<u8>> {
    path.strip_prefix(root)
        .ok()
        .map(|rel| rel.as_os_str().as_bytes().to_vec())
}

/// `rel` below `root`.
fn absolute(root: &Path, rel: &[u8]) -> PathBuf {
    if rel.is_empty() {
        root.to_owned()
    } else {
        root.join(OsStr::from_bytes(rel))
    }
}

/// `parent/name`, relative to the root.
fn join(parent: &[u8], name: &[u8]) -> Vec<u8> {
    let mut rel = Vec::with_capacity(parent.len() + 1 + name.len());
    rel.extend_from_slice(parent);
    if !parent.is_empty() {
        rel.push(b'/');
    }
    rel.extend_from_slice(name);
    rel
}

/// `names`, the outermost first, joined as [`join`] joins each to the
/// path before it, in one buffer: a path of depth d costs its own bytes,
/// where joining one name at a time copied each of its d prefixes, the
/// cube of a branch's depth for the paths of all its directories.
fn joined(names: &[&[u8]]) -> Vec<u8> {
    let mut rel = Vec::with_capacity(names.iter().map(|name| name.len() + 1).sum());
    for name in names {
        if !rel.is_empty() {
            rel.push(b'/');
        }
        rel.extend_from_slice(name);
    }
    rel
}

/// What is read again: what the history reports changed, as paths
/// relative to the root, and what the saved scan says to read, as its
/// directories' ids. A path is built only for what the host's history
/// reports, never for what the file holds, so that the sets hold the
/// file's directories linearly in their number, whatever their depth.
#[derive(Debug, Default)]
struct Changes {
    /// Directories whose own entries changed, or one of their entries'
    /// attributes: their listings are read again, and their
    /// subdirectories' too.
    changed: HashSet<Vec<u8>>,
    /// Directories whose whole subtree is read again.
    deep: HashSet<Vec<u8>>,
    /// Saved directories whose whole subtree is read again: where the scan
    /// entered a volume whose history cannot stand in for a read.
    deep_saved: HashSet<u32>,
    /// Saved directories that hold an entry of the volatile set: their
    /// listings are read again, and their subdirectories decided as any
    /// directory's are.
    volatile: HashSet<u32>,
    /// Every directory on the way down to one of `changed` and `deep`,
    /// which the walk reads to reach them.
    above: HashSet<Vec<u8>>,
    /// Every saved directory on the way down to one of `volatile` and
    /// `deep_saved`.
    above_saved: HashSet<u32>,
    /// The id ranges of `deep_saved`'s subtrees (`id..=last_id`), merged
    /// where they meet, in order.
    deep_ranges: Vec<(u32, u32)>,
    /// The whole tree is read from disk, nothing taken from the saved scan:
    /// the root, or a directory above it, may have been renamed away and
    /// back, and what changed below it meanwhile is recorded under another
    /// path.
    whole: bool,
}

impl Changes {
    /// The directories reported, each counted once: the saved scan's
    /// directories in the subtrees read whole (their union, merged as
    /// [`Changes::close`] merges them), each one reported changed outside
    /// them, and each path reported that the saved scan does not hold. A
    /// subtree inside another counts no directory twice, so the count is
    /// at most the saved scan's directories and the paths it does not
    /// hold.
    fn count(&self, saved: &Saved) -> usize {
        let mut unheld: HashSet<&[u8]> = HashSet::new();
        let mut ranges: Vec<(u32, u32)> = self
            .deep_saved
            .iter()
            .filter_map(|&id| saved.dir(id))
            .map(|dir| (dir.id, dir.last_id))
            .collect();
        for rel in &self.deep {
            match saved.at(rel) {
                Some(dir) => ranges.push((dir.id, dir.last_id)),
                None => {
                    unheld.insert(rel);
                }
            }
        }
        let ranges = merged(ranges);
        let mut changed: HashSet<u32> = HashSet::new();
        for rel in &self.changed {
            match saved.at(rel) {
                Some(dir) if !in_ranges(&ranges, dir.id) => {
                    changed.insert(dir.id);
                }
                Some(_) => {}
                None => {
                    unheld.insert(rel);
                }
            }
        }
        let deep: usize = ranges
            .iter()
            .map(|&(first, last)| saved.dirs_within(first, last))
            .sum();
        deep + changed.len() + unheld.len()
    }

    /// Fills `above` and `above_saved` from the rest, and `deep_ranges`. A
    /// directory already in either has every directory above it there too,
    /// so the climb from each stops at the first it meets: the paths' bytes
    /// are hashed about once each, not once for each directory below them
    /// (the cube of a branch's depth where its every level holds a change),
    /// and each saved directory is climbed through once, by its parent's id
    /// (`saved`), which the layout holds below its own.
    fn close(&mut self, saved: &Saved) {
        for &id in self.volatile.iter().chain(&self.deep_saved) {
            let mut at = saved.dir(id);
            while let Some(dir) = at.filter(|dir| dir.id != 0 && dir.parent < dir.id) {
                if !self.above_saved.insert(dir.parent) {
                    break;
                }
                at = saved.dir(dir.parent);
            }
        }
        self.deep_ranges = merged(
            self.deep_saved
                .iter()
                .filter_map(|&id| saved.dir(id))
                .map(|dir| (dir.id, dir.last_id))
                .collect(),
        );
        for rel in self.changed.iter().chain(&self.deep) {
            let mut at = rel.len();
            while let Some(slash) = rel[..at].iter().rposition(|&c| c == b'/') {
                if self.above.contains(&rel[..slash]) {
                    break;
                }
                self.above.insert(rel[..slash].to_vec());
                at = slash;
            }
            if !rel.is_empty() {
                self.above.insert(Vec::new());
            }
        }
    }

    /// Whether the directory at `rel`, below `parent`, the saved directory
    /// `id`, is read from disk whatever the saved scan says of it.
    fn reads(&self, parent: &[u8], rel: &[u8], id: u32) -> bool {
        self.changed.contains(parent)
            || self.changed.contains(rel)
            || self.volatile.contains(&id)
            || self.above.contains(rel)
            || self.above_saved.contains(&id)
            || self.under_deep(rel)
            || self.in_deep_saved(id)
    }

    /// Whether the saved directory `id` is at or below one of `deep_saved`.
    fn in_deep_saved(&self, id: u32) -> bool {
        in_ranges(&self.deep_ranges, id)
    }

    /// Whether `rel` is at or below a subtree read whole.
    fn under_deep(&self, rel: &[u8]) -> bool {
        if self.deep.is_empty() {
            return false;
        }
        if self.deep.contains(rel) || self.deep.contains(&b""[..]) {
            return true;
        }
        rel.iter()
            .enumerate()
            .filter(|&(_, &c)| c == b'/')
            .any(|(i, _)| self.deep.contains(&rel[..i]))
    }
}

/// Id ranges (`id..=last_id`), sorted and merged where they meet.
fn merged(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (first, last) in ranges {
        match merged.last_mut() {
            Some((_, end)) if first <= *end => *end = (*end).max(last),
            _ => merged.push((first, last)),
        }
    }
    merged
}

/// Whether `id` is in one of `ranges`, sorted and merged ([`merged`]).
fn in_ranges(ranges: &[(u32, u32)], id: u32) -> bool {
    let at = ranges.partition_point(|&(first, _)| first <= id);
    at > 0 && ranges[at - 1].1 >= id
}

/// A directory of the saved scan, as the checks and the walk read it.
#[derive(Debug)]
struct SavedDir {
    id: u32,
    last_id: u32,
    /// The parent's id; the root's own.
    parent: u32,
    name: Box<[u8]>,
    mtime: i64,
    ctime: i64,
    dev: u64,
    flags: u32,
    errors: Option<i32>,
}

/// A volume the saved scan met.
#[derive(Debug)]
struct SavedVolume {
    dev: u64,
    mnt_id: u64,
    mount_point: Vec<u8>,
    fs_type: String,
    read_only: bool,
    entered: bool,
    reason: Option<String>,
    case_sensitive: Option<bool>,
    normalization: String,
    mark: Option<FsEventsMark>,
    total_bytes: Option<u64>,
    free_bytes: Option<u64>,
    used_bytes: Option<u64>,
    options: Vec<String>,
    atime_updates: Option<AtimeUpdates>,
}

/// The saved scan's directories and volumes, read once.
#[derive(Debug)]
struct Saved {
    /// In id order.
    dirs: Vec<SavedDir>,
    /// Each directory's subdirectories, by name: their places in `dirs`.
    children: HashMap<u32, HashMap<Box<[u8]>, usize>>,
    volumes: Vec<SavedVolume>,
    /// Each device's first row in `volumes`.
    by_dev: HashMap<u64, usize>,
    attrs: Attrs,
    /// Files the excludes left out, which the index does not hold.
    excluded_files: u64,
    clones_unavailable: bool,
}

impl Saved {
    fn load(index: &Index) -> Result<Saved, CoreError> {
        let corrupt = |e: rusqlite::Error| index.corrupt(&e);
        let db = index.db();
        let dirs = load_dirs(db, index.len(), index.kept("dirs")).map_err(corrupt)?;
        let atime_updates = index.column_or_null("scan_volumes", "atime_updates");
        let volumes = long_values(db, || {
            load_volumes(db, index.kept("scan_volumes"), atime_updates)
        })
        .map_err(corrupt)?;
        let mut children: HashMap<u32, HashMap<Box<[u8]>, usize>> = HashMap::new();
        for (at, dir) in dirs.iter().enumerate().skip(1) {
            children
                .entry(dir.parent)
                .or_default()
                .insert(dir.name.clone(), at);
        }
        let excluded_dirs = dirs
            .iter()
            .filter(|d| d.flags & (EXCLUDED | EXCLUDED_CACHE) != 0)
            .count() as u64;
        let meta = index.meta();
        Ok(Saved {
            dirs,
            children,
            by_dev: by_dev(&volumes),
            volumes,
            attrs: index.attrs(),
            excluded_files: meta.excluded_count.saturating_sub(excluded_dirs),
            clones_unavailable: meta.clones_unavailable,
        })
    }

    /// The directory with id `id`.
    fn dir(&self, id: u32) -> Option<&SavedDir> {
        self.dirs
            .binary_search_by_key(&id, |d| d.id)
            .ok()
            .map(|at| &self.dirs[at])
    }

    /// The subdirectory `name` of the directory `parent`.
    fn child(&self, parent: u32, name: &[u8]) -> Option<&SavedDir> {
        self.children
            .get(&parent)?
            .get(name)
            .map(|&at| &self.dirs[at])
    }

    /// The directory at `rel` below the root.
    fn at(&self, rel: &[u8]) -> Option<&SavedDir> {
        let mut dir = self.dirs.first()?;
        for name in rel.split(|&c| c == b'/').filter(|n| !n.is_empty()) {
            dir = self.child(dir.id, name)?;
        }
        Some(dir)
    }

    /// The path of `dir` below the root.
    fn rel(&self, dir: &SavedDir) -> Vec<u8> {
        let mut names = Vec::new();
        let mut at = dir;
        while at.id != 0 {
            names.push(&at.name[..]);
            match self.dir(at.parent) {
                Some(parent) => at = parent,
                None => break,
            }
        }
        names.reverse();
        joined(&names)
    }

    /// The directories whose ids are from `first` to `last`.
    fn dirs_within(&self, first: u32, last: u32) -> usize {
        let from = self.dirs.partition_point(|d| d.id < first);
        let to = self.dirs.partition_point(|d| d.id <= last);
        to.saturating_sub(from)
    }

    /// The volume on `dev`: its first row.
    fn volume(&self, dev: u64) -> Option<&SavedVolume> {
        self.by_dev.get(&dev).map(|&at| &self.volumes[at])
    }

    /// Whether `dir` is where the scan crossed onto another volume.
    fn crossing(&self, dir: &SavedDir) -> bool {
        dir.id != 0
            && self
                .dir(dir.parent)
                .is_some_and(|parent| parent.dev != dir.dev)
    }

    /// Whether `dir` is where the scan crossed onto a mount: onto another
    /// volume, or, where the walk marks a mount's root (Linux), onto a bind
    /// mount of the same filesystem, whose device does not change. Not a
    /// firmlink, through which a scan of `/` reaches the Data volume, and
    /// which no mount table lists.
    fn mount_point(&self, dir: &SavedDir) -> bool {
        dir.id != 0
            && dir.flags & FIRMLINK == 0
            && (self.crossing(dir) || dir.flags & Flags::MOUNT_ROOT.bits() != 0)
    }

    /// Whether the scan read `dir`'s entries: not excluded, not unreadable,
    /// not a mount it did not enter.
    fn entered(&self, dir: &SavedDir) -> bool {
        dir.flags & (EXCLUDED | EXCLUDED_CACHE) == 0
            && dir.errors.is_none()
            && (!self.crossing(dir) || self.volume(dir.dev).is_some_and(|v| v.entered))
    }

    /// The volume the root is on, when the scan entered it.
    fn root_volume(&self) -> Option<&SavedVolume> {
        let dev = self.dirs.first()?.dev;
        self.volumes.iter().find(|v| v.entered && v.dev == dev)
    }

    /// Where the scan read each volume, by device: the root, on its own
    /// volume, and each directory where it entered a volume below the root,
    /// their ids in id order. One pass over the directories, which builds
    /// no path: [`entered_points`] counts them before any is built.
    fn entry_points(&self) -> HashMap<u64, Vec<u32>> {
        let mut points: HashMap<u64, Vec<u32>> = HashMap::new();
        if let Some(root) = self.dirs.first() {
            points.entry(root.dev).or_default().push(root.id);
        }
        for dir in &self.dirs {
            if self.crossing(dir) && self.entered(dir) {
                points.entry(dir.dev).or_default().push(dir.id);
            }
        }
        points
    }
}

/// Each device's first row in `volumes`, as [`Saved::volume`] finds it.
fn by_dev(volumes: &[SavedVolume]) -> HashMap<u64, usize> {
    let mut by_dev = HashMap::new();
    for (at, volume) in volumes.iter().enumerate() {
        by_dev.entry(volume.dev).or_insert(at);
    }
    by_dev
}

/// The saved scan's directories, in id order, from a scan of `len`
/// entries. Each row is checked as the reader checks it ([`dir_ids`]):
/// [`Saved::rel`] climbs the parents to the root, and
/// [`Saved::dirs_within`] counts from a directory to its `last_id`. They
/// hold no more than the file does (`kept`), each name no more than
/// `NAME_BYTES`.
fn load_dirs(db: &Connection, len: u32, mut kept: Kept) -> rusqlite::Result<Vec<SavedDir>> {
    let mut stmt = db.prepare(
        "SELECT id, last_id, parent_id, name, mtime, ctime, dev, flags, errors, files_end \
         FROM dirs ORDER BY id",
    )?;
    let rows = stmt.query_map([], |row| {
        let id: u32 = row.get(0)?;
        let last_id: u32 = row.get(1)?;
        let parent: Option<u32> = row.get(2)?;
        dir_ids(id, parent, row.get(9)?, last_id, len)?;
        let name = name_of("dirs", id, row.get(3)?)?;
        kept.row(name.len())?;
        Ok(SavedDir {
            id,
            last_id,
            parent: parent.unwrap_or(id),
            name: name.into_boxed_slice(),
            mtime: row.get(4)?,
            ctime: row.get(5)?,
            dev: unsigned(row.get(6)?),
            flags: row.get(7)?,
            errors: row.get(8)?,
        })
    })?;
    rows.collect()
}

/// The volumes the saved scan met, holding no more than the file does
/// (`kept`): read under the longer limit (`long_values`). `atime_updates`
/// names the column, or is `NULL` for a file saved before it.
fn load_volumes(
    db: &Connection,
    mut kept: Kept,
    atime_updates: &str,
) -> rusqlite::Result<Vec<SavedVolume>> {
    let mut stmt = db.prepare(&format!(
        "SELECT dev, mnt_id, mount_point, fs_type, read_only, entered, reason, case_sensitive, \
         normalization, fsevents_uuid, fsevents_event_id, os_build, total_bytes, free_bytes, \
         options, used_bytes, {atime_updates} FROM scan_volumes ORDER BY rowid",
    ))?;
    let rows = stmt.query_map([], |row| {
        let uuid: Option<String> = row.get(9)?;
        let event_id: Option<i64> = row.get(10)?;
        let os_build: Option<String> = row.get(11)?;
        let mark = match (uuid, event_id, os_build) {
            (Some(uuid), Some(event_id), Some(os_build)) => Some(FsEventsMark {
                uuid,
                event_id: unsigned(event_id),
                os_build,
            }),
            _ => None,
        };
        let options: Option<String> = row.get(14)?;
        let mount_point: Vec<u8> = row.get(2)?;
        let fs_type: String = row.get(3)?;
        let reason: Option<String> = row.get(6)?;
        let normalization: String = row.get(8)?;
        let atime_updates: Option<String> = row.get(16)?;
        let texts = mark
            .as_ref()
            .map_or(0, |mark| mark.uuid.len() + mark.os_build.len());
        kept.row(
            texts
                + mount_point.len()
                + fs_type.len()
                + reason.as_ref().map_or(0, String::len)
                + normalization.len()
                + options.as_ref().map_or(0, String::len)
                + atime_updates.as_ref().map_or(0, String::len),
        )?;
        Ok(SavedVolume {
            dev: unsigned(row.get(0)?),
            mnt_id: unsigned(row.get(1)?),
            mount_point,
            fs_type,
            read_only: row.get(4)?,
            entered: row.get(5)?,
            reason,
            case_sensitive: row.get(7)?,
            normalization,
            mark,
            total_bytes: row.get::<_, Option<i64>>(12)?.map(unsigned),
            free_bytes: row.get::<_, Option<i64>>(13)?.map(unsigned),
            used_bytes: row.get::<_, Option<i64>>(15)?.map(unsigned),
            options: options
                .filter(|o| !o.is_empty())
                .map(|o| o.split(',').map(str::to_owned).collect())
                .unwrap_or_default(),
            atime_updates: atime_updates.as_deref().and_then(AtimeUpdates::named),
        })
    })?;
    rows.collect()
}

/// An index's signed integer as the unsigned value it stores.
#[allow(clippy::cast_sign_loss)]
fn unsigned(value: i64) -> u64 {
    value as u64
}

/// What the merge did.
#[derive(Debug, Clone)]
pub struct Merged {
    /// The counts of the merged scan, as a full walk's would be: the
    /// directories read and those taken from the saved scan.
    pub summary: WalkSummary,
    /// The directories read from disk.
    pub rescanned_dirs: u64,
}

/// Walks `root` with `opts` through `provider`, reading from disk what
/// `plan` says changed and taking the rest from `index`, the saved scan it
/// was planned from, and delivers the merged tree's events to `sink`, as a
/// full walk would deliver its own. The volumes are marked with the event
/// id sampled before the replays, read by `history`.
///
/// # Errors
///
/// [`Stop::Walk`] when the walk fails, [`Stop::Index`] when the saved scan
/// cannot be read, [`Stop::Fallback`] (`post_check_failed`) when the
/// post-check finds a directory or a file the history did not account for.
pub fn merge(
    plan: &Plan,
    index: &Index,
    root: &Path,
    opts: &WalkOptions,
    provider: &dyn Provider,
    history: &dyn History,
    sink: &mut dyn FnMut(ScanEvent),
) -> Result<Merged, Stop> {
    if root != plan.root {
        return Err(Stop::fallback(
            Fallback::PostCheckFailed,
            format!(
                "the saved scan's root {} is {} now",
                plan.root.display(),
                root.display()
            ),
        ));
    }
    let pruning = Pruning {
        inner: provider,
        plan,
        decisions: Mutex::new(HashMap::from([(
            root.to_owned(),
            Decision::Read((!plan.changes.whole).then_some(0)),
        )])),
        reading: Mutex::new(HashMap::new()),
        grafts: Mutex::new(Vec::new()),
        reads: AtomicU64::new(0),
    };
    let mut tap = Tap {
        sink,
        history,
        event_id: plan.event_id,
        next_dir: 1,
        volumes: HashSet::new(),
        excluded_dirs: 0,
    };
    let started = Instant::now();
    let walked = duscope_walk::walk_with(&pruning, root, opts, |event| tap.push(event))
        .map_err(Stop::Walk)?;
    let rescanned_dirs = pruning.reads.load(Ordering::Relaxed);
    let mut grafts = pruning
        .grafts
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    grafts.sort_by_key(|g| g.saved);
    log::info!(
        "incremental walk: {rescanned_dirs} directories read, {} subtrees taken from the saved \
         scan in {:.3} s",
        grafts.len(),
        started.elapsed().as_secs_f64()
    );
    let grafted = Instant::now();
    let mut graft = Grafting::new(plan, index, provider, opts, &mut tap)?;
    let mut rows = SubtreeRows::prepare(index).map_err(|e| graft.corrupt(&e))?;
    for (at, one) in grafts.iter().enumerate() {
        graft.run(one, at, &mut rows)?;
    }
    let Grafting {
        counts, sampled, ..
    } = graft;
    log::info!(
        "incremental merge: {} entries taken from the saved scan in {:.3} s",
        counts.entries,
        grafted.elapsed().as_secs_f64()
    );
    post_check(&sampled, &plan.saved, &grafts, index)?;
    let mut summary = walked;
    summary.entries += counts.entries;
    summary.dirs += counts.dirs;
    summary.unreadable_dirs += counts.unreadable_dirs;
    summary.entry_errors += counts.entry_errors;
    summary.skipped_dirs += counts.skipped_dirs;
    summary.volumes += counts.volumes;
    summary.mounts_excluded += counts.mounts_excluded;
    // The files the excludes leave out are not in the index, which keeps no
    // count of them by directory: they are counted as the saved scan
    // counted them. The directories are counted as the merged tree holds
    // them, the walk's and the saved scan's alike, each once (the tap sees
    // both). A walk of the whole tree counted both itself.
    if !plan.changes.whole {
        summary.excluded = plan.saved.excluded_files + tap.excluded_dirs;
    }
    summary.clones_unavailable |= plan.saved.clones_unavailable && counts.entries > 0;
    Ok(Merged {
        summary,
        rescanned_dirs,
    })
}

/// What becomes of a directory the walk is about to read.
#[derive(Debug, Clone, Copy)]
enum Decision {
    /// Read from disk; the saved directory it was, if the scan held it.
    Read(Option<u32>),
    /// Taken from the saved scan: the saved directory's id.
    Graft(u32),
}

/// A directory the walk listed and the saved scan fills.
#[derive(Debug)]
struct Grafted {
    dir: DirId,
    saved: u32,
    path: PathBuf,
}

/// The walk's provider for an incremental rescan: the platform's, which
/// reads every directory the plan says to read, and reads nothing of the
/// others, whose contents the saved scan gives.
struct Pruning<'a> {
    inner: &'a dyn Provider,
    plan: &'a Plan,
    /// What becomes of each directory the walk has listed, by its path.
    decisions: Mutex<HashMap<PathBuf, Decision>>,
    /// The saved directory of each directory being read, for the names its
    /// read left for later.
    reading: Mutex<HashMap<DirId, Option<u32>>>,
    grafts: Mutex<Vec<Grafted>>,
    reads: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Pruning<'_> {
    /// Starts the read of `dir`, as decided when its parent was read: a
    /// directory the walk did not list (the root, one reached through a
    /// link) is read.
    fn start(&self, dir: &DirHandle) -> Decision {
        // Built from the names on the way up, once for both uses.
        let path = dir.path();
        let decision = lock(&self.decisions)
            .remove(&path)
            .unwrap_or(Decision::Read(None));
        match decision {
            Decision::Graft(saved) => {
                lock(&self.grafts).push(Grafted {
                    dir: dir.id(),
                    saved,
                    path,
                });
            }
            Decision::Read(saved) => {
                self.reads.fetch_add(1, Ordering::Relaxed);
                lock(&self.reading).insert(dir.id(), saved);
            }
        }
        decision
    }

    /// Decides for each subdirectory among `entries`, just read from `dir`
    /// (the saved directory `saved`), before the walk takes them.
    fn decide(&self, dir: &DirHandle, saved: Option<u32>, entries: &[Entry]) {
        let mut subdirs = entries.iter().filter(|e| e.kind == Kind::Dir).peekable();
        if subdirs.peek().is_none() {
            return;
        }
        // Built once for every subdirectory, and only when there is one.
        let path = dir.path();
        let decided: Vec<_> = subdirs
            .map(|entry| {
                let decision = match saved {
                    Some(parent) => self.plan.decide(&path, parent, entry),
                    None => Decision::Read(None),
                };
                (path.join(entry.name.as_os_str()), decision)
            })
            .collect();
        lock(&self.decisions).extend(decided);
    }
}

impl Plan {
    /// What becomes of `entry`, a subdirectory just read from the directory
    /// at `parent_path`, the saved directory `parent`.
    fn decide(&self, parent_path: &Path, parent: u32, entry: &Entry) -> Decision {
        let Some(saved) = self.saved.child(parent, entry.name.as_bytes()) else {
            return Decision::Read(None);
        };
        let read = Decision::Read(Some(saved.id));
        let Some(parent_rel) = relative(&self.root, parent_path) else {
            return read;
        };
        let rel = join(&parent_rel, entry.name.as_bytes());
        // Renamed away and back, a directory keeps its times but its
        // ctime, and what changed below it meanwhile is recorded under the
        // other path: its parent's entries changed, and its ctime moved. Its
        // own entries changed, or its attributes, move its ctime too, which
        // its times alone cannot tell from a rename: either way, where its
        // parent's entries changed, it is read whole. So is one whose ctime
        // moved where the history reports neither its parent's entries nor
        // its own: renamed away and back after the replay, while its parent
        // is read for another reason, it would be saved with its new ctime,
        // and the next rescan, whose history holds the rename, would find
        // that ctime unmoved.
        if entry.ctime_ns != saved.ctime
            && (self.changes.changed.contains(&parent_rel) || !self.changes.changed.contains(&rel))
        {
            return Decision::Read(None);
        }
        if self.changes.reads(&parent_rel, &rel, saved.id) || !self.saved.entered(saved) {
            return read;
        }
        // Its times are its identity: another directory put in its place,
        // or its own entries changed, would differ.
        if (entry.mtime_ns, entry.ctime_ns, entry.dev) != (saved.mtime, saved.ctime, saved.dev) {
            return read;
        }
        Decision::Graft(saved.id)
    }
}

impl Provider for Pruning<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let Decision::Read(saved) = self.start(dir) else {
            return Ok(());
        };
        let from = out.len();
        let read = self.inner.read_dir(dir, opts, out, errs);
        self.decide(dir, saved, &out[from.min(out.len())..]);
        read
    }

    fn read_dir_split(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
    ) -> io::Result<()> {
        let Decision::Read(saved) = self.start(dir) else {
            return Ok(());
        };
        let from = out.len();
        let read = self.inner.read_dir_split(dir, opts, out, errs, later);
        self.decide(dir, saved, &out[from.min(out.len())..]);
        read
    }

    fn read_dir_streaming(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
        flush: &mut Flush<'_>,
    ) -> io::Result<()> {
        let Decision::Read(saved) = self.start(dir) else {
            return Ok(());
        };
        // The entries not yet decided start here: the walk takes every one
        // at a flush.
        let from = Cell::new(out.len());
        let mut decide_then_flush =
            |out: &mut Vec<Entry>, errs: &mut Vec<ScanError>, later: &mut Vec<NameRef>| {
                self.decide(dir, saved, &out[from.get().min(out.len())..]);
                flush(out, errs, later);
                from.set(out.len());
            };
        let read =
            self.inner
                .read_dir_streaming(dir, opts, out, errs, later, &mut decide_then_flush);
        self.decide(dir, saved, &out[from.get().min(out.len())..]);
        read
    }

    fn stat_names(
        &self,
        dir: &DirHandle,
        names: &[NameRef],
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let from = out.len();
        let read = self.inner.stat_names(dir, names, opts, out, errs);
        let saved = lock(&self.reading).get(&dir.id()).copied().flatten();
        self.decide(dir, saved, &out[from.min(out.len())..]);
        read
    }

    fn times_listing(&self) -> bool {
        self.inner.times_listing()
    }

    fn skip(&self, dir: &DirHandle, entry: &Entry, opts: &WalkOptions) -> Option<Skip> {
        self.inner.skip(dir, entry, opts)
    }

    fn untriggered_automount(&self, entry: &Entry) -> bool {
        self.inner.untriggered_automount(entry)
    }

    fn clones_unavailable(&self, opts: &WalkOptions) -> bool {
        self.inner.clones_unavailable(opts)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn mount_info(&self, path: &Path, dev: u64) -> io::Result<VolumeInfo> {
        self.inner.mount_info(path, dev)
    }

    fn mounts(&self, dir: &Path) -> io::Result<Vec<MountPoint>> {
        self.inner.mounts(dir)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }

    fn follow(&self, path: &Path, opts: &WalkOptions) -> io::Result<(PathBuf, Entry)> {
        self.inner.follow(path, opts)
    }

    fn cachedir_tag(&self, dir: &Path) -> bool {
        self.inner.cachedir_tag(dir)
    }

    fn open_for_write(&self, under: &Path) -> Vec<PathBuf> {
        self.inner.open_for_write(under)
    }

    fn worker_started(&self) {
        self.inner.worker_started();
    }

    fn default_threads(&self) -> usize {
        self.inner.default_threads()
    }
}

/// Where the merged scan's events go: the caller's sink, with each entered
/// volume marked at the plan's event id, and what the merge needs of them
/// counted on the way.
struct Tap<'s> {
    sink: &'s mut dyn FnMut(ScanEvent),
    history: &'s dyn History,
    event_id: u64,
    /// One past the highest directory id delivered.
    next_dir: u32,
    /// The mount ids of the volumes delivered.
    volumes: HashSet<u64>,
    /// Directories the excludes kept out, the walk's and the saved scan's.
    excluded_dirs: u64,
}

impl Tap<'_> {
    fn push(&mut self, mut event: ScanEvent) {
        match &mut event {
            ScanEvent::Entry(entry) => {
                if let Some(dir) = entry.dir {
                    self.next_dir = self.next_dir.max(dir.get().saturating_add(1));
                }
            }
            ScanEvent::Volume(volume) => {
                self.volumes.insert(volume.mnt_id);
                volume.fsevents = if volume.entered() {
                    self.history.mark(volume.dev, self.event_id)
                } else {
                    None
                };
            }
            ScanEvent::Skipped { reason, .. } => {
                if matches!(
                    reason,
                    Skip::Excluded | Skip::ExcludedCache | Skip::Containers
                ) {
                    self.excluded_dirs += 1;
                }
            }
            _ => {}
        }
        (self.sink)(event);
    }
}

/// What the saved scan gave the merge.
#[derive(Debug, Default)]
struct Counts {
    entries: u64,
    dirs: u64,
    unreadable_dirs: u64,
    entry_errors: u64,
    skipped_dirs: u64,
    volumes: u64,
    mounts_excluded: u64,
}

/// A grafted directory open while its subtree's rows are delivered: its
/// saved id, its new id, its device and its mount id. Its path is the
/// [`Ancestry`]'s.
#[derive(Debug, Clone, Copy)]
struct Placed {
    saved: u32,
    dir: DirId,
    dev: u64,
    mnt_id: u64,
}

/// A grafted directory the scan read, for the post-check: the graft it is
/// under (its place in the merge's grafts), its saved id, and its saved
/// times. Its path is built again only if it is picked ([`grafted_path`]).
#[derive(Debug, Clone, Copy)]
struct Sampled {
    graft: usize,
    saved: u32,
    mtime: i64,
    ctime: i64,
}

/// The two reads of a grafted subtree's rows, its directories' and its
/// files', each by its id range, the grafted directory's own row first:
/// prepared once for the merge, which runs them for every subtree it takes
/// from the saved scan. They are not fields of [`Grafting`], which
/// delivers each row while the files' read is open.
struct SubtreeRows<'a> {
    dirs: Statement<'a>,
    files: Statement<'a>,
}

impl<'a> SubtreeRows<'a> {
    fn prepare(index: &'a Index) -> rusqlite::Result<SubtreeRows<'a>> {
        let db = index.db();
        Ok(SubtreeRows {
            dirs: db.prepare(
                "SELECT id, parent_id, name, apparent, allocated, mtime, ctime, dev, flags, \
                 errors, atime, btime, mode, uid, gid, last_id, files_end FROM dirs \
                 WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
            )?,
            files: db.prepare(
                "SELECT id, parent_id, name, apparent, allocated, mtime, ctime, atime, btime, \
                 mode, uid, gid, nlink, kind, flags FROM files WHERE id BETWEEN ?1 AND ?2 \
                 ORDER BY id",
            )?,
        })
    }

    /// The `dirs` rows with ids `first..=last`, counted in `kept`, each
    /// name no more than `NAME_BYTES`.
    fn dirs(&mut self, first: u32, last: u32, kept: &mut Kept) -> rusqlite::Result<Vec<DirRow>> {
        let rows = self.dirs.query_map([first, last], |row| {
            let id: u32 = row.get(0)?;
            let name = name_of("dirs", id, row.get(2)?)?;
            kept.row(name.len())?;
            Ok(DirRow {
                id,
                parent: row.get(1)?,
                last_id: row.get(15)?,
                files_end: row.get(16)?,
                name,
                apparent: unsigned(row.get(3)?),
                allocated: unsigned(row.get(4)?),
                mtime: row.get(5)?,
                ctime: row.get(6)?,
                dev: unsigned(row.get(7)?),
                flags: row.get(8)?,
                errors: row.get(9)?,
                full: full_at(row, 10)?,
            })
        })?;
        rows.collect()
    }
}

/// Fills the directories the walk took from the saved scan with their
/// saved subtrees, in id order: pre-order, so a directory comes before
/// what it holds.
struct Grafting<'a, 's> {
    plan: &'a Plan,
    index: &'a Index,
    provider: &'a dyn Provider,
    opts: &'a WalkOptions,
    tap: &'a mut Tap<'s>,
    /// Each hard-linked file and clone member's id.
    shared: HashSet<u32>,
    /// What each directory listed but could not read, by its id.
    errors: HashMap<u32, Vec<(Vec<u8>, i32)>>,
    /// The rows of the grafted subtrees, which the new scan holds: no more
    /// than the saved scan's file does.
    kept: Kept,
    counts: Counts,
    /// The grafted directories the scan read, for the post-check.
    sampled: Vec<Sampled>,
}

/// A `dirs` row below a grafted directory.
struct DirRow {
    id: u32,
    parent: u32,
    last_id: u32,
    files_end: u32,
    name: Vec<u8>,
    apparent: u64,
    allocated: u64,
    mtime: i64,
    ctime: i64,
    dev: u64,
    flags: u32,
    errors: Option<i32>,
    full: Option<FullAttrs>,
}

impl DirRow {
    /// Where its row lies.
    fn at(&self) -> crate::index::reader::Placed {
        crate::index::reader::Placed {
            id: self.id,
            parent: Some(self.parent),
            dir: Some((self.files_end, self.last_id)),
        }
    }
}

/// A `files` row below a grafted directory.
struct FileRow {
    id: u32,
    parent: u32,
    name: Vec<u8>,
    apparent: u64,
    allocated: u64,
    mtime: i64,
    ctime: i64,
    full: Option<FullAttrs>,
    nlink: u32,
    kind: String,
    flags: u32,
}

impl FileRow {
    /// Where its row lies.
    fn at(&self) -> crate::index::reader::Placed {
        crate::index::reader::Placed {
            id: self.id,
            parent: Some(self.parent),
            dir: None,
        }
    }
}

/// The `--attrs full` columns at `at` (atime, btime, mode, uid, gid): none
/// where the mode is null, as for an entry read without them.
fn full_at(row: &Row<'_>, at: usize) -> rusqlite::Result<Option<FullAttrs>> {
    let mode: Option<u32> = row.get(at + 2)?;
    let Some(mode) = mode else {
        return Ok(None);
    };
    Ok(Some(FullAttrs {
        atime_ns: row.get::<_, Option<i64>>(at)?.unwrap_or(0),
        btime_ns: row.get(at + 1)?,
        mode,
        uid: row.get::<_, Option<u32>>(at + 3)?.unwrap_or(0),
        gid: row.get::<_, Option<u32>>(at + 4)?.unwrap_or(0),
    }))
}

impl<'a, 's> Grafting<'a, 's> {
    fn new(
        plan: &'a Plan,
        index: &'a Index,
        provider: &'a dyn Provider,
        opts: &'a WalkOptions,
        tap: &'a mut Tap<'s>,
    ) -> Result<Grafting<'a, 's>, Stop> {
        let corrupt = |e: rusqlite::Error| Stop::Index(index.corrupt(&e));
        let db = index.db();
        // Both reads keep every row: no more than the file holds, each
        // name no more than `NAME_BYTES`.
        let mut kept = index.kept("shared_members and scan_errors");
        let shared = db
            .prepare("SELECT id FROM shared_members")
            .and_then(|mut stmt| {
                stmt.query_map([], |row| {
                    kept.row(0)?;
                    row.get::<_, u32>(0)
                })?
                .collect::<rusqlite::Result<HashSet<u32>>>()
            })
            .map_err(corrupt)?;
        let mut errors: HashMap<u32, Vec<(Vec<u8>, i32)>> = HashMap::new();
        db.prepare("SELECT dir_id, name, errno FROM scan_errors")
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |row| {
                    let dir: u32 = row.get(0)?;
                    let name = error_name(dir, row.get(1)?)?;
                    kept.row(name.len())?;
                    Ok((dir, name, row.get(2)?))
                })?;
                for row in rows {
                    let (dir, name, errno) = row?;
                    errors.entry(dir).or_default().push((name, errno));
                }
                Ok(())
            })
            .map_err(corrupt)?;
        Ok(Grafting {
            plan,
            index,
            provider,
            opts,
            tap,
            shared,
            errors,
            kept: index.kept("the grafted dirs and files"),
            counts: Counts::default(),
            sampled: Vec::new(),
        })
    }

    fn corrupt(&self, e: &rusqlite::Error) -> Stop {
        Stop::Index(self.index.corrupt(e))
    }

    /// Delivers the saved subtree of one grafted directory, the `graft`th
    /// of the merge, read through `rows`. The grafted directories open
    /// above the row delivered are held as one path ([`Ancestry`]): the
    /// rows come in id order, pre-order, so a row's parent is the innermost
    /// directory whose subtree holds it. Each row, the grafted directory's
    /// own first, is held to the layout before it is delivered ([`Ids`]):
    /// every id from the directory's to its `last_id`, none left out, each
    /// row where the rows before it place it. A read that a damaged page
    /// ends early, an id no row holds, or a row whose parent is not the
    /// directory whose subtree holds it fails the rescan, `index_corrupt`,
    /// before it writes: a graft that left them out would write a smaller
    /// tree than the disk holds, which reads as sound.
    fn run(
        &mut self,
        grafted: &Grafted,
        graft: usize,
        rows: &mut SubtreeRows<'_>,
    ) -> Result<(), Stop> {
        let plan: &'a Plan = self.plan;
        let Some(top) = plan.saved.dir(grafted.saved) else {
            return Ok(());
        };
        let (first, last) = (top.id, top.last_id);
        let mnt_id = self.mnt_id(top.dev, None);
        let mut placed: Ancestry<Placed> = Ancestry::default();
        let topped = Placed {
            saved: first,
            dir: grafted.dir,
            dev: top.dev,
            mnt_id,
        };
        placed.enter_at(&grafted.path, i64::from(last), topped);
        self.errors_of(first, grafted.dir);
        let mut ids = Ids::new(self.index, first, last).map_err(|e| self.corrupt(&e))?;
        let dirs = rows
            .dirs(first, last, &mut self.kept)
            .map_err(|e| self.corrupt(&e))?;
        let mut files = rows
            .files
            .query([first, last])
            .map_err(|e| self.corrupt(&e))?;
        let mut dirs = dirs.into_iter().peekable();
        while let Some(row) = files.next().map_err(|e| self.corrupt(&e))? {
            let id: u32 = row.get(0).map_err(|e| self.corrupt(&e))?;
            let name = row
                .get(2)
                .and_then(|name| name_of("files", id, name))
                .map_err(|e| self.corrupt(&e))?;
            let file = FileRow {
                id,
                parent: row.get(1).map_err(|e| self.corrupt(&e))?,
                name,
                apparent: row
                    .get::<_, i64>(3)
                    .map(unsigned)
                    .map_err(|e| self.corrupt(&e))?,
                allocated: row
                    .get::<_, i64>(4)
                    .map(unsigned)
                    .map_err(|e| self.corrupt(&e))?,
                mtime: row.get(5).map_err(|e| self.corrupt(&e))?,
                ctime: row.get(6).map_err(|e| self.corrupt(&e))?,
                full: full_at(row, 7).map_err(|e| self.corrupt(&e))?,
                nlink: row.get(12).map_err(|e| self.corrupt(&e))?,
                kind: row.get(13).map_err(|e| self.corrupt(&e))?,
                flags: row.get(14).map_err(|e| self.corrupt(&e))?,
            };
            self.kept
                .row(file.name.len() + file.kind.len())
                .map_err(|e| self.corrupt(&e))?;
            while let Some(dir) = dirs.next_if(|d| d.id < file.id) {
                self.graft_dir(&mut ids, &dir, &mut placed, (graft, first))?;
            }
            ids.hold(&file.at()).map_err(|e| self.corrupt(&e))?;
            self.file(&file, &mut placed)?;
        }
        for dir in dirs {
            self.graft_dir(&mut ids, &dir, &mut placed, (graft, first))?;
        }
        ids.done().map_err(|e| self.corrupt(&e))
    }

    /// Holds a `dirs` row of the `graft`th graft, of the directory `top`
    /// ([`Ids`]), and delivers it unless it is the grafted directory's
    /// own, which the walk delivered.
    fn graft_dir(
        &mut self,
        ids: &mut Ids<'_>,
        row: &DirRow,
        placed: &mut Ancestry<Placed>,
        (graft, top): (usize, u32),
    ) -> Result<(), Stop> {
        ids.hold(&row.at()).map_err(|e| self.corrupt(&e))?;
        if row.id != top {
            self.dir(row, placed, graft);
        }
        Ok(())
    }

    /// The mount id of the volume on `dev`: the saved scan's, else the
    /// parent's (`within`), else the device.
    fn mnt_id(&self, dev: u64, within: Option<u64>) -> u64 {
        self.plan
            .saved
            .volume(dev)
            .map_or_else(|| within.unwrap_or(dev), |v| v.mnt_id)
    }

    /// The entries `dir` listed but could not read.
    fn errors_of(&mut self, saved: u32, dir: DirId) {
        for (name, errno) in self.errors.remove(&saved).unwrap_or_default() {
            self.counts.entry_errors += 1;
            self.tap.push(ScanEvent::Error(ScanError {
                dir,
                name: NameRef::new(&name),
                errno,
            }));
        }
    }

    fn full(&self, full: Option<FullAttrs>) -> Option<FullAttrs> {
        (self.plan.saved.attrs == Attrs::Full)
            .then_some(full)
            .flatten()
    }

    /// Delivers a saved directory, the `graft`th graft's, and whatever its
    /// row says the scan did with it.
    fn dir(&mut self, row: &DirRow, placed: &mut Ancestry<Placed>, graft: usize) {
        placed.close_before(i64::from(row.id));
        let Some(&Placed {
            saved: parent_id,
            dir: parent,
            dev: parent_dev,
            mnt_id: parent_mnt,
        }) = placed.top()
        else {
            return;
        };
        if parent_id != row.parent {
            return;
        }
        let crossing = row.dev != parent_dev;
        let boundary = match (crossing, row.flags & FIRMLINK != 0) {
            (false, _) => Boundary::None,
            (true, true) => Boundary::Firmlink,
            (true, false) => Boundary::Mount,
        };
        let mnt_id = if crossing {
            self.mnt_id(row.dev, None)
        } else {
            parent_mnt
        };
        let dir = DirId::new(self.tap.next_dir);
        self.tap.next_dir = self.tap.next_dir.saturating_add(1);
        placed.enter(
            OsStr::from_bytes(&row.name),
            i64::from(row.last_id),
            Placed {
                saved: row.id,
                dir,
                dev: row.dev,
                mnt_id,
            },
        );
        self.counts.entries += 1;
        self.counts.dirs += 1;
        self.tap.push(ScanEvent::Entry(Entry {
            name: NameRef::new(&row.name),
            parent,
            dir: Some(dir),
            kind: Kind::Dir,
            apparent: row.apparent,
            allocated: row.allocated,
            mtime_ns: row.mtime,
            ctime_ns: row.ctime,
            nlink: 0,
            dev: row.dev,
            ino: 0,
            mnt_id,
            share: Share::None,
            boundary,
            flags: Flags::from_bits_truncate(row.flags & 0xff),
            full: self.full(row.full),
        }));
        let volume = crossing
            .then(|| self.volume(row.dev, mnt_id, placed.path()))
            .flatten();
        let skip = if row.flags & SKIPPED_CONTAINERS != 0 {
            Some(Skip::Containers)
        } else if row.flags & EXCLUDED_CACHE != 0 {
            Some(Skip::ExcludedCache)
        } else if row.flags & EXCLUDED != 0 {
            Some(Skip::Excluded)
        } else {
            volume.filter(|v| !v.entered).map(|v| {
                v.reason
                    .as_deref()
                    .and_then(skip_named)
                    .unwrap_or(Skip::Kernel)
            })
        };
        if let Some(reason) = skip {
            self.counts.skipped_dirs += 1;
            self.tap.push(ScanEvent::Skipped {
                dir,
                reason,
                automount: false,
            });
            self.tap.push(ScanEvent::DirClosed { dir, errno: None });
        } else if let Some(errno) = row.errors {
            self.counts.unreadable_dirs += 1;
            self.tap.push(ScanEvent::DirClosed {
                dir,
                errno: Some(errno),
            });
        } else {
            self.sampled.push(Sampled {
                graft,
                saved: row.id,
                mtime: row.mtime,
                ctime: row.ctime,
            });
        }
        self.errors_of(row.id, dir);
    }

    /// Delivers the volume on `dev` the first time a grafted directory
    /// crosses onto it, read as the walk reads a volume it meets; returns
    /// the saved scan's row of it.
    fn volume(&mut self, dev: u64, mnt_id: u64, path: &Path) -> Option<&'a SavedVolume> {
        let plan: &'a Plan = self.plan;
        let saved = plan.saved.volume(dev)?;
        if !self.tap.volumes.insert(mnt_id) {
            return Some(saved);
        }
        let read = if saved.entered {
            self.provider.volume(path)
        } else {
            self.provider.mount_info(path, dev)
        };
        let mut volume = read.unwrap_or_else(|_| VolumeInfo {
            dev,
            mnt_id,
            mount_point: PathBuf::from(OsStr::from_bytes(&saved.mount_point)),
            fs_type: saved.fs_type.clone(),
            class: VolumeClass::Local,
            read_only: saved.read_only,
            case_sensitive: saved.case_sensitive,
            normalization: if saved.normalization == "insensitive" {
                duscope_walk::Normalization::Insensitive
            } else {
                duscope_walk::Normalization::None
            },
            options: saved.options.clone(),
            atime_updates: saved.atime_updates,
            total_bytes: saved.total_bytes.unwrap_or(0),
            free_bytes: saved.free_bytes.unwrap_or(0),
            used_bytes: saved.used_bytes,
            space: None,
            reason: None,
            fsevents: None,
        });
        volume.dev = dev;
        volume.mnt_id = mnt_id;
        volume.reason = if saved.entered {
            None
        } else {
            Some(
                saved
                    .reason
                    .as_deref()
                    .and_then(skip_named)
                    .unwrap_or(Skip::Kernel),
            )
        };
        self.counts.volumes += 1;
        self.counts.mounts_excluded += u64::from(!saved.entered);
        self.tap.push(ScanEvent::Volume(volume));
        Some(saved)
    }

    /// Delivers a saved file: as the saved scan recorded it, or, for one
    /// that shares its inode or its blocks, read again.
    fn file(&mut self, row: &FileRow, placed: &mut Ancestry<Placed>) -> Result<(), Stop> {
        placed.close_before(i64::from(row.id));
        let Some(&Placed {
            saved,
            dir: parent,
            dev,
            mnt_id,
        }) = placed.top()
        else {
            return Ok(());
        };
        if saved != row.parent {
            return Ok(());
        }
        let sharing = row.nlink > 1
            || self.shared.contains(&row.id)
            || row.flags & (Flags::MAY_SHARE | Flags::SHARES_ALL).bits() != 0;
        let entry = if sharing {
            let path = placed.path().join(OsStr::from_bytes(&row.name));
            let read = self.provider.root(&path, self.opts);
            match read {
                Ok(entry) if entry.kind != Kind::Dir && kind_name(entry.kind) == row.kind => {
                    Entry {
                        name: NameRef::new(&row.name),
                        parent,
                        dir: None,
                        ..entry
                    }
                }
                _ => {
                    return Err(Stop::fallback(
                        Fallback::PostCheckFailed,
                        format!(
                            "{} changed, but the history reports no change to its directory",
                            path.display()
                        ),
                    ));
                }
            }
        } else {
            Entry {
                name: NameRef::new(&row.name),
                parent,
                dir: None,
                kind: match row.kind.as_str() {
                    "file" => Kind::File,
                    "symlink" => Kind::Symlink,
                    _ => Kind::Unknown,
                },
                apparent: row.apparent,
                allocated: row.allocated,
                mtime_ns: row.mtime,
                ctime_ns: row.ctime,
                nlink: row.nlink,
                dev,
                ino: 0,
                mnt_id,
                share: Share::None,
                boundary: Boundary::None,
                flags: Flags::from_bits_truncate(row.flags & 0xff),
                full: self.full(row.full),
            }
        };
        self.counts.entries += 1;
        self.tap.push(ScanEvent::Entry(entry));
        Ok(())
    }
}

/// The skip reason a `scan_volumes.reason` names.
fn skip_named(reason: &str) -> Option<Skip> {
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
    .find(|skip| skip.as_str() == reason)
}

/// The post-check: a random 1% of the directories taken from the saved
/// scan, at least [`POST_CHECK_MIN`], read again and compared on `mtime`
/// and `ctime`. One that differs, or cannot be read, fails it. Each picked
/// directory's path is built from `saved` under its graft in `grafts`, and
/// read, one at a time: the sample holds no path.
fn post_check(
    sampled: &[Sampled],
    saved: &Saved,
    grafts: &[Grafted],
    index: &Index,
) -> Result<(), Stop> {
    let started = Instant::now();
    let want = sampled
        .len()
        .div_ceil(100)
        .max(POST_CHECK_MIN.min(sampled.len()));
    let picked = sample(sampled.len(), want);
    for &i in &picked {
        let Sampled {
            graft,
            saved: id,
            mtime,
            ctime,
        } = sampled[i];
        let path = grafts
            .get(graft)
            .and_then(|grafted| grafted_path(saved, grafted, id))
            .ok_or_else(|| {
                Stop::Index(index.corrupt(&misplaced(
                    "dirs",
                    id,
                    "its parents do not lead up to the directory it was taken under",
                )))
            })?;
        let stamped = stamp_dirs(std::iter::once(path.as_path()), false).pop();
        let same = stamped.is_some_and(|stamped| {
            stamped.is_ok_and(|s| s.mtime_ns == mtime && s.ctime_ns == ctime)
        });
        if !same {
            return Err(Stop::fallback(
                Fallback::PostCheckFailed,
                format!(
                    "{} changed, but the history reports no change to it",
                    path.display()
                ),
            ));
        }
    }
    log::info!(
        "post-check: {} of {} directories taken from the saved scan read again in {:.3} s",
        picked.len(),
        sampled.len(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// The path of the saved directory `id`, taken from the saved scan under
/// `grafted`: the graft's path joined with the names on the way down from
/// it, as the merge joined them. `None` where the saved scan's parents do
/// not lead up to the graft, which they do in a file a scan wrote.
fn grafted_path(saved: &Saved, grafted: &Grafted, id: u32) -> Option<PathBuf> {
    let mut names: Vec<&[u8]> = Vec::new();
    let mut at = saved.dir(id)?;
    while at.id != grafted.saved {
        // Each parent is below its child (`dir_ids`): the climb ends.
        if at.parent >= at.id {
            return None;
        }
        names.push(&at.name);
        at = saved.dir(at.parent)?;
    }
    let mut path = grafted.path.clone();
    for name in names.iter().rev() {
        path.push(OsStr::from_bytes(name));
    }
    Some(path)
}

/// `want` distinct indexes below `len`, at random, in order.
fn sample(len: usize, want: usize) -> Vec<usize> {
    if want >= len {
        return (0..len).collect();
    }
    let seed = crate::index::random_bytes().map_or_else(
        |_| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            u64::from(now.subsec_nanos()) ^ now.as_secs()
        },
        u64::from_le_bytes,
    );
    // xorshift64*, enough to spread a sample.
    let mut state = seed | 1;
    let mut next = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };
    // Floyd's algorithm: `want` distinct picks in `want` draws.
    let mut picked = HashSet::with_capacity(want);
    for j in len - want..len {
        let bound = u64::try_from(j + 1).unwrap_or(u64::MAX);
        let t = usize::try_from(next() % bound).unwrap_or(j);
        if !picked.insert(t) {
            picked.insert(j);
        }
    }
    let mut picked: Vec<usize> = picked.into_iter().collect();
    picked.sort_unstable();
    picked
}

#[cfg(test)]
mod tests;
