//! The staleness sweep of `scans --check`: every directory a saved scan
//! holds, its modification and status-change times read again through
//! [`duscope_walk::stamp_dirs`], the later of the two compared with the
//! scan's for exact equality. A directory whose names changed (an entry
//! added, removed or renamed) or whose inode did (its mode, owner, links)
//! differs; one that is gone, is no longer a directory, or cannot be read
//! differs too, since nothing then says it is as the scan found it. A file
//! written in place under an unchanged directory does not: the sweep is
//! structural, and costs one call per directory, never a rescan.
//!
//! A directory touched while the scan ran counts as changed, whatever it
//! reads now (mlocate's rule): its recorded time lies between the scan's
//! start, less two seconds, and its finish, plus two seconds. The
//! walk reads a directory's times before it lists the directory, and a
//! second change in the same clock tick as the first (a few milliseconds
//! on a Linux kernel without fine-grained timestamps, two seconds on FAT)
//! leaves the times as the walk read them: such a change would otherwise
//! read as none for good. The bounds are `scan_meta.started_at` and
//! `finished_at`, which every index holds; they are the system clock's,
//! but in a scan taken with the test clock (`--test-now`, or
//! `DUSCOPE_TEST_NOW` in a debug build), where the window lies around that
//! clock instead.
//!
//! A scan that followed symbolic links recorded a link to a directory as
//! the directory: its directories are read following links, as its walk
//! read them.
//!
//! A directory under a name no listing returns (empty, `.`, `..`, or with a
//! slash: an index file no scan wrote) is not read, and counts as changed,
//! so a crafted file cannot lead the sweep outside its root.
//!
//! Before any of that, every row of `dirs` and `files` is held to the
//! index's layout, as a query holds the rows it reads
//! (`rows_keep_the_layout`). A query reads only the rows its answer needs,
//! so a damaged row it never reaches goes unreported; here it does not, and
//! the verb fails `index_corrupt` with nothing read from the tree.
//!
//! `scans --check` holds the rows to more than their layout first
//! ([`checked`]): every directory's stored totals, counts and newest time
//! against its subtree's rows, `type_stats` against the files, each file's
//! kind and extension, every name below the root, and the link and clone
//! groups' first ids (`rows::rows_keep_their_promises`).
//!
//! The answer is only ever reported: nothing reads it to skip work.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::CoreError;
use crate::ancestry::Ancestry;
use crate::index::Index;
use crate::index::reader::{
    Nesting, Placed, dir_ids, file_ids, layout_error, missing, name_length, not_a_name,
    unentered_ids,
};

mod rows;

use crate::query::TreeView;
pub(crate) use rows::hold_totals;

/// Directories read per call to [`duscope_walk::stamp_dirs`]: the paths of
/// a chunk are held at once, never a whole scan's.
const CHUNK: usize = 4096;

/// The bytes of paths a chunk holds before it is read, beside [`CHUNK`]:
/// 4,096 paths of 256 bytes. A deep tree's paths are long (a name of up to
/// 1 KiB a level), and a chunk of them is read sooner, so that it holds
/// this much and one path more at most. An honest tree's chunks seldom
/// reach it.
const CHUNK_BYTES: usize = 1 << 20;

/// How far before the scan's start and after its finish a directory's
/// recorded time still counts as touched while the scan ran: the coarsest
/// timestamps a directory gets (two seconds for a modification on FAT, one
/// on HFS+ and on ext3's small inodes, a clock tick on a Linux kernel
/// without fine-grained timestamps), and a clock a little off between the
/// scan and the filesystem.
const TOUCHED_MARGIN_NS: i64 = 2_000_000_000;

/// What the sweep found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sweep {
    /// The directories compared: read again, or counted as changed unread.
    pub dir_count: u64,
    /// Those that differ from the scan, or were touched while it ran.
    pub changed_count: u64,
    /// The first of them in the scan's order (pre-order: an ancestor before
    /// what lies under it).
    pub first_changed: Option<PathBuf>,
}

impl Sweep {
    /// Whether the tree changed since the scan: `structurally_stale`. A
    /// sweep that compared no directory cannot say the tree is unchanged,
    /// and is stale too.
    pub fn stale(&self) -> bool {
        self.changed_count > 0 || self.dir_count == 0
    }
}

/// The directories waiting to be read: their paths end to end in one
/// buffer, which every chunk reuses, so that a sweep allocates for paths as
/// often as the longest grows, not once a directory. A deep tree's paths
/// take megabytes each, and an allocation each, every one larger than the
/// last, left the allocator holding the square of the depth in pages.
#[derive(Default)]
struct Chunk {
    /// The paths, end to end.
    paths: Vec<u8>,
    /// The directories, in order.
    pending: Vec<Pending>,
}

/// A directory waiting in a chunk: where its path ends in the chunk's
/// buffer, and the later of the times the scan recorded; none for one not
/// to be read, which counts as changed.
struct Pending {
    end: usize,
    latest_ns: Option<i64>,
}

impl Chunk {
    /// Adds the directory at `path`.
    fn push(&mut self, path: &Path, latest_ns: Option<i64>) {
        self.paths.extend_from_slice(path.as_os_str().as_bytes());
        self.pending.push(Pending {
            end: self.paths.len(),
            latest_ns,
        });
    }

    /// Whether it is to be read before another directory is added.
    fn full(&self) -> bool {
        self.pending.len() == CHUNK || self.paths.len() >= CHUNK_BYTES
    }

    /// Each directory with its path, in order.
    fn each(&self) -> impl Iterator<Item = (&Path, &Pending)> {
        let starts = std::iter::once(0).chain(self.pending.iter().map(|p| p.end));
        starts.zip(&self.pending).map(|(start, pending)| {
            let path = Path::new(OsStr::from_bytes(&self.paths[start..pending.end]));
            (path, pending)
        })
    }

    /// The bytes it holds: the buffer and the entries, as allocated.
    fn bytes(&self) -> usize {
        self.paths.capacity() + self.pending.capacity() * std::mem::size_of::<Pending>()
    }
}

/// Whether a directory listing can return `name`: not empty, `.` or `..`,
/// and without a slash, as a verb that reads it holds it ([`not_a_name`]).
/// A name it cannot comes from a file no scan wrote, and would lead the
/// sweep outside the root.
fn listable(name: &[u8]) -> bool {
    not_a_name(name).is_none()
}

/// Sweeps every directory `index` holds, but those strictly under its root
/// and at or under one of `leave_out`, absolute paths with no symlinks (the
/// index directory, whose files a save adds to). The root is always read:
/// where it lies at or under one of `leave_out`, it is the only directory
/// read.
///
/// # Errors
///
/// [`CoreError::IndexCorrupt`] when a row of `dirs` or `files` breaks the
/// index's layout or an id below `n_entries` has no row, or the index's
/// directories or its scan options cannot be read.
pub fn sweep(index: &Index, leave_out: &[PathBuf]) -> Result<Sweep, CoreError> {
    swept(index, leave_out).map(|(found, _)| found)
}

/// [`sweep`], after every row of `index` is held to what the format
/// promises of it beyond its layout: each directory's `cum_apparent`,
/// `cum_allocated`, `cum_du_compatible`, `n_files`, `n_dirs`, `max_mtime`
/// and `depth` to what the rows of its subtree make, `type_stats` to the
/// files, each file's `kind` to those a row of `files` holds and its `ext`
/// to its name's, every name below the root to a name a directory lists,
/// and each link and clone group's `first_id` to its lowest member. What
/// `scans --check` runs.
///
/// # Errors
///
/// As [`sweep`]'s, and [`CoreError::IndexCorrupt`] for the first row that
/// breaks one of those promises.
pub fn checked(index: &Index, leave_out: &[PathBuf]) -> Result<Sweep, CoreError> {
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    rows_keep_the_layout(index).map_err(corrupt)?;
    rows::rows_keep_their_promises(index).map_err(corrupt)?;
    swept_from(index, leave_out).map(|(found, _)| found)
}

/// [`sweep`], and the most bytes of paths it held at once: the path it is
/// at, what puts that path back on the way up, and the chunk waiting to be
/// read, as allocated. They are the depth times a name, and a chunk of
/// [`CHUNK`] paths or [`CHUNK_BYTES`] bytes and one path more, which its
/// buffer's growth may double. Each directory's whole path is copied into
/// the chunk, so the bytes copied are the sum of the paths' lengths, the
/// square of a chain's depth: `stamp_dirs` reads a path, and each must be
/// whole when it does. What is held at once stays the chunk's.
fn swept(index: &Index, leave_out: &[PathBuf]) -> Result<(Sweep, usize), CoreError> {
    rows_keep_the_layout(index).map_err(|e| index.corrupt(&e))?;
    swept_from(index, leave_out)
}

/// [`swept`], on an index whose layout holds.
fn swept_from(index: &Index, leave_out: &[PathBuf]) -> Result<(Sweep, usize), CoreError> {
    let started = Instant::now();
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    let (options, _) = crate::rescan::options(index)?;
    let meta = index.meta();
    // Touched while the scan ran, with the margin on either side.
    let touched = meta.started_at.saturating_sub(TOUCHED_MARGIN_NS)
        ..=meta.finished_at.saturating_add(TOUCHED_MARGIN_NS);
    let root = index.root_path().to_owned();
    // A root inside a directory left out: everything under it is too.
    let root_left_out = leave_out.iter().any(|out| root.starts_with(out));
    let mut found = Sweep {
        dir_count: 0,
        changed_count: 0,
        first_changed: None,
    };
    let mut stmt = index
        .db()
        .prepare("SELECT id, last_id, name, mtime, ctime FROM dirs ORDER BY id")
        .map_err(corrupt)?;
    let mut rows = stmt.query([]).map_err(corrupt)?;
    // The path of the directory reached, and the directories above it:
    // one path, never one a directory.
    let mut ancestry: Ancestry<()> = Ancestry::default();
    // The last id of a subtree left out, while the rows are inside it.
    let mut skip_to: Option<i64> = None;
    // The last id of a subtree under a name no listing returns, while the
    // rows are inside it: none of it is read.
    let mut unread_to: Option<i64> = None;
    let mut chunk = Chunk::default();
    // The most bytes of paths held at once.
    let mut most = 0usize;
    while let Some(row) = rows.next().map_err(corrupt)? {
        let id: i64 = row.get(0).map_err(corrupt)?;
        let last_id: i64 = row.get(1).map_err(corrupt)?;
        if skip_to.is_some_and(|last| id <= last) {
            continue;
        }
        skip_to = None;
        ancestry.close_before(id);
        if unread_to.is_some_and(|last| id > last) {
            unread_to = None;
        }
        // The root, and only it, has no directory open above it; it is
        // never left out.
        let below = ancestry.top().is_some();
        if below {
            // An id that does not fit is refused by the layout's check.
            let entry = u32::try_from(id).unwrap_or(u32::MAX);
            let name: Vec<u8> = row.get(2).map_err(corrupt)?;
            name_length("dirs", entry, &name).map_err(corrupt)?;
            if unread_to.is_none() && !listable(&name) {
                unread_to = Some(last_id);
            }
            ancestry.enter(OsStr::from_bytes(&name), last_id, ());
        } else {
            ancestry.enter_at(&root, last_id, ());
        }
        if below && (root_left_out || leave_out.iter().any(|out| out == ancestry.path())) {
            ancestry.leave();
            skip_to = Some(last_id);
            continue;
        }
        let mtime: i64 = row.get(3).map_err(corrupt)?;
        // An import records no change time: nothing proves its directory
        // unchanged, and it counts as changed, as one not read does.
        let ctime: Option<i64> = row.get(4).map_err(corrupt)?;
        let latest = ctime.map(|ctime| mtime.max(ctime));
        let during = latest.is_some_and(|latest| touched.contains(&latest));
        if during {
            log::debug!("{}: touched while the scan ran", ancestry.path().display());
        }
        chunk.push(
            ancestry.path(),
            latest.filter(|_| unread_to.is_none() && !during),
        );
        most = most.max(ancestry.bytes() + chunk.bytes());
        if chunk.full() {
            compare(&mut chunk, options.follow_symlinks, &mut found);
        }
    }
    compare(&mut chunk, options.follow_symlinks, &mut found);
    // The sweep's cost, the index read included, for -v.
    log::info!(
        "swept {} directories in {:.3} s: {} changed",
        found.dir_count,
        started.elapsed().as_secs_f64(),
        found.changed_count
    );
    Ok((found, most))
}

/// Holds every row of `dirs` and `files` to the layout, through the
/// functions the reader holds a row to it with, so the two cannot disagree:
/// a NULL or a value that does not fit fails here as it does there. `NOT
/// INDEXED`: the rows come from the tables a query reads, never from a
/// covering index, whose content `PRAGMA quick_check` does not compare with
/// its table and a crafted file can make say anything.
///
/// The two tables are read side by side in id order, which is pre-order,
/// with the directories whose subtrees hold the current id open: the ids
/// must run from 0 to `n_entries - 1` with none left out and none in both
/// tables, and each entry below the root must lie where its parent's ids
/// place it (a file up to the parent's `files_end`, a directory after it
/// with its subtree inside the parent's), so that a walk over the ids or
/// down the tree meets nothing the reader would refuse. A directory the
/// scan listed without entering holds no rows ([`unentered_ids`]).
pub(crate) fn rows_keep_the_layout(index: &Index) -> rusqlite::Result<()> {
    let db = index.db();
    let len = index.len();
    let mut dir_rows = db.prepare(
        "SELECT id, parent_id, files_end, last_id, flags FROM dirs NOT INDEXED ORDER BY id",
    )?;
    let mut dirs = dir_rows.query([])?;
    let mut next_dir = || -> rusqlite::Result<Option<Placed>> {
        let Some(row) = dirs.next()? else {
            return Ok(None);
        };
        let (id, parent, files_end, last) = (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        dir_ids(id, parent, files_end, last, len)?;
        unentered_ids(id, row.get(4)?, files_end, last)?;
        Ok(Some(Placed {
            id,
            parent,
            dir: Some((files_end, last)),
        }))
    };
    let mut file_rows = db.prepare("SELECT id, parent_id FROM files NOT INDEXED ORDER BY id")?;
    let mut files = file_rows.query([])?;
    let mut next_file = || -> rusqlite::Result<Option<Placed>> {
        let Some(row) = files.next()? else {
            return Ok(None);
        };
        let (id, parent) = (row.get(0)?, row.get(1)?);
        file_ids(id, parent)?;
        Ok(Some(Placed {
            id,
            parent: Some(parent),
            dir: None,
        }))
    };
    let (mut dir, mut file) = (next_dir()?, next_file()?);
    // The directories whose subtrees hold the id reached.
    let mut nesting = Nesting::new(0);
    // The id the rows have reached.
    let mut expected = 0u32;
    loop {
        let row = match (&dir, &file) {
            (None, None) => break,
            (Some(d), Some(f)) if d.id == f.id => {
                return Err(layout_error(format!(
                    "dirs and files both have a row with id {}",
                    d.id
                )));
            }
            (Some(d), Some(f)) if d.id < f.id => dir.take(),
            (Some(_), None) => dir.take(),
            _ => file.take(),
        };
        let Some(row) = row else { break };
        if row.id != expected {
            return Err(missing(expected, len));
        }
        if row.id >= len {
            return Err(layout_error(format!(
                "a row has id {}, which is not below n_entries {len}",
                row.id
            )));
        }
        nesting.hold(&row)?;
        if row.dir.is_some() {
            dir = next_dir()?;
        } else {
            file = next_file()?;
        }
        expected = row.id.saturating_add(1);
    }
    if expected < len {
        return Err(missing(expected, len));
    }
    Ok(())
}

/// Reads the stamps of the directories in `chunk`, following links when
/// the scan did, compares each with the scan's, and empties it.
fn compare(chunk: &mut Chunk, follow_symlinks: bool, found: &mut Sweep) {
    let read = chunk.each().filter(|(_, p)| p.latest_ns.is_some());
    let mut stamps =
        duscope_walk::stamp_dirs(read.map(|(path, _)| path), follow_symlinks).into_iter();
    for (path, pending) in chunk.each() {
        found.dir_count += 1;
        // The stamps are of the directories read, in order.
        let same = pending.latest_ns.is_some_and(|latest| match stamps.next() {
            Some(Ok(stamp)) => stamp.latest_ns() == latest,
            Some(Err(e)) => {
                log::debug!("{}: {e}", path.display());
                false
            }
            None => false,
        });
        if !same {
            if found.changed_count == 0 {
                found.first_changed = Some(path.to_owned());
            }
            found.changed_count += 1;
        }
    }
    chunk.paths.clear();
    chunk.pending.clear();
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, FileTimes, Permissions};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use duscope_testkit::TestEnv;
    use duscope_walk::{Attrs, WalkOptions, walk};

    use super::{CHUNK, CHUNK_BYTES, Pending, TOUCHED_MARGIN_NS, checked, sweep, swept_from};
    use crate::ancestry::Ancestry;
    use crate::arena::Arena;
    use crate::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
    use crate::rollup::roll_up;

    /// Scans `root` and saves the scan under `dir`, as one that started
    /// and finished at the epoch, long before the tree was made.
    fn save(root: &Path, dir: &Path) -> Index {
        save_timed(root, dir, None)
    }

    /// Now, Unix nanoseconds.
    fn now_ns() -> i64 {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        i64::try_from(since.as_nanos()).unwrap()
    }

    /// Scans `root` and saves the scan under `dir`; with `started`, as a
    /// scan that started then and finished when the walk did.
    fn save_timed(root: &Path, dir: &Path, started: Option<i64>) -> Index {
        let mut arena = Arena::new(Attrs::Basic);
        walk(root, &WalkOptions::default(), |event| {
            arena.push(event).unwrap();
        })
        .unwrap();
        let finished = started.map_or(0, |_| now_ns());
        let rollup = roll_up(&mut arena);
        let id = ScanId::parse("c4ec0000c4ec").unwrap();
        let root = root.as_os_str().as_bytes().to_vec();
        let meta = ScanMeta {
            scan_id: id.clone(),
            root: root.clone(),
            root_as_given: root,
            started_at: started.unwrap_or(0),
            finished_at: finished,
            options: "{}".to_owned(),
            platform: duscope_walk::system(),
            scanning_uid: 0,
            thread_count: 1,
            size_kind: "allocated",
            volume_total: 0,
            volume_free: 0,
            unaccounted_bytes: None,
            error_count: 0,
            vanished_count: 0,
            excluded_count: 0,
            clones_unavailable: false,
            incremental: false,
            parent_scan_id: None,
            source: "scan".to_owned(),
            tool_version: "0.2.0".to_owned(),
        };
        IndexWriter::write(&arena, &rollup, &meta, dir).unwrap();
        Index::open(&index_path(dir, &id)).unwrap()
    }

    /// Waits out a clock tick, so a change after the scan gets a later time
    /// than the tree's own: Linux stamps times from a clock that moves once
    /// a tick (a few milliseconds), and the scan of a small tree takes less.
    fn settle() {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    /// Moves `dir`'s modification time a day ahead of the clock, so that the
    /// next change to it reads as one however coarse the clock: the change
    /// sets the time to the present. Ahead, not back: the sweep compares the
    /// later of a directory's two times, and setting the modification time
    /// also sets the status-change time, which nothing can set back, to now.
    fn ahead(dir: &Path) {
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(86_400);
        File::open(dir)
            .unwrap()
            .set_times(FileTimes::new().set_modified(later))
            .unwrap();
    }

    /// A tree of eight directories and a file.
    fn tree(env: &TestEnv) -> PathBuf {
        let root = env.work_dir().join("tree");
        for dir in ["a/b/c", "a/d", "e/f", "g"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("a/b/file"), b"x").unwrap();
        root
    }

    #[test]
    fn p5_core_02_an_untouched_tree_sweeps_fresh() {
        let env = TestEnv::new();
        let root = tree(&env);
        let index = save(&root, &env.tmp_dir());
        let found = sweep(&index, &[]).unwrap();
        assert_eq!(found.dir_count, 8);
        assert_eq!(found.changed_count, 0);
        assert_eq!(found.first_changed, None);
        assert!(!found.stale());
        // Writing a file in place changes no directory: the sweep is
        // structural.
        fs::write(root.join("a/b/file"), b"longer now").unwrap();
        assert!(!sweep(&index, &[]).unwrap().stale());
    }

    #[test]
    fn p5_core_02_each_structural_change_makes_the_scan_stale() {
        let env = TestEnv::new();
        let root = tree(&env);
        let index = save(&root, &env.tmp_dir());
        settle();
        // Each change in its own directory: an entry added, a mode
        // changed, a directory removed, one replaced by a file.
        fs::write(root.join("a/b/c/new"), b"").unwrap();
        let found = sweep(&index, &[]).unwrap();
        assert_eq!(found.changed_count, 1);
        assert_eq!(found.first_changed.as_deref(), Some(&*root.join("a/b/c")));
        fs::set_permissions(root.join("a/d"), Permissions::from_mode(0o700)).unwrap();
        assert_eq!(sweep(&index, &[]).unwrap().changed_count, 2);
        // Gone: it and its parent, whose names changed.
        fs::remove_dir(root.join("e/f")).unwrap();
        let found = sweep(&index, &[]).unwrap();
        assert_eq!(found.changed_count, 4);
        assert_eq!(found.dir_count, 8);
        // Pre-order: the first changed is the earliest in the scan.
        assert_eq!(found.first_changed.as_deref(), Some(&*root.join("a/b/c")));
        fs::remove_dir(root.join("g")).unwrap();
        fs::write(root.join("g"), b"").unwrap();
        assert_eq!(sweep(&index, &[]).unwrap().changed_count, 6);
    }

    #[test]
    fn p5_core_02_a_name_no_listing_returns_is_never_read() {
        let env = TestEnv::new();
        let root = tree(&env);
        let dir = env.tmp_dir();
        let index = save(&root, &dir);
        let file = index.file().to_owned();
        drop(index);
        // A crafted file: `e` renamed to lead outside the root.
        for name in [&b".."[..], b"../..", b"", b"."] {
            let db = rusqlite::Connection::open(&file).unwrap();
            db.execute(
                "UPDATE dirs SET name = ?1 WHERE parent_id = 0 AND name IN (X'65', X'2e2e', X'2e2e2f2e2e', X'', X'2e')",
                [name],
            )
            .unwrap();
            drop(db);
            let index = Index::open(&file).unwrap();
            let found = sweep(&index, &[]).unwrap();
            // It and the directory under it count as changed, unread; the
            // rest reads fresh.
            assert_eq!((found.dir_count, found.changed_count), (8, 2), "{name:?}");
        }
    }

    #[test]
    fn p5_core_02_the_index_directory_under_the_root_is_left_out() {
        let env = TestEnv::new();
        let root = tree(&env);
        // The index directory inside the tree, made before the scan: the
        // save then adds its file there.
        let dir = root.join("e/index");
        fs::create_dir(&dir).unwrap();
        // The save adds `scans/` to `dir` only a walk after `create_dir`:
        // within one clock tick on a kernel with coarse timestamps, which a
        // scan dated at the epoch has no touched-while-it-ran window to
        // catch. A time ahead of the clock makes that change tell, and the
        // later one in `e`.
        ahead(&dir);
        ahead(&root.join("e"));
        let index = save(&root, &dir);
        let found = sweep(&index, std::slice::from_ref(&dir)).unwrap();
        assert!(!found.stale(), "{found:?}");
        // The index directory and its scans/ are not read.
        assert_eq!(found.dir_count, 8);
        // Unless left in: its scans/ came after the scan.
        let found = sweep(&index, &[]).unwrap();
        assert_eq!(found.first_changed.as_deref(), Some(&*dir));
        // Above it, a change still counts.
        fs::create_dir(root.join("e/new")).unwrap();
        let found = sweep(&index, std::slice::from_ref(&dir)).unwrap();
        assert_eq!(found.changed_count, 1);
        assert_eq!(found.first_changed.as_deref(), Some(&*root.join("e")));
    }

    #[test]
    fn p5_core_02_a_directory_touched_while_the_scan_ran_counts_as_changed() {
        let env = TestEnv::new();
        let root = tree(&env);
        // The tree older than the margin when the scan starts.
        let margin = std::time::Duration::from_nanos(TOUCHED_MARGIN_NS.unsigned_abs());
        std::thread::sleep(margin + std::time::Duration::from_millis(100));
        let started = now_ns();
        // Changed once the scan started, before the walk read it: the walk
        // records the new times, and a second change in the same clock tick
        // after the read would leave them as recorded.
        fs::write(root.join("a/b/new"), b"").unwrap();
        let index = save_timed(&root, &env.tmp_dir(), Some(started));
        let found = sweep(&index, &[]).unwrap();
        assert_eq!(found.dir_count, 8);
        assert_eq!(found.changed_count, 1, "{found:?}");
        assert_eq!(found.first_changed.as_deref(), Some(&*root.join("a/b")));
        assert!(found.stale());
    }

    #[test]
    fn p5_core_02_the_root_is_read_even_inside_a_directory_left_out() {
        let env = TestEnv::new();
        let root = tree(&env);
        let index = save(&root, &env.tmp_dir());
        settle();
        // The root is the index directory, or lies under it: the root is
        // read, and nothing under it.
        for out in [root.clone(), env.work_dir()] {
            let found = sweep(&index, std::slice::from_ref(&out)).unwrap();
            assert_eq!((found.dir_count, found.changed_count), (1, 0), "{out:?}");
            assert!(!found.stale());
        }
        fs::create_dir(root.join("new")).unwrap();
        let found = sweep(&index, std::slice::from_ref(&root)).unwrap();
        assert_eq!(found.first_changed.as_deref(), Some(&*root));
        assert!(found.stale());
    }

    #[test]
    fn p5_core_02_a_sweep_that_compares_no_directory_is_stale() {
        let env = TestEnv::new();
        let root = tree(&env);
        // A scan of a single file, which holds no directory. (A saved scan
        // whose `dirs` rows are deleted leaves ids that no row holds, which
        // `Index::open` refuses.)
        let index = save(&root.join("a/b/file"), &env.tmp_dir());
        assert_eq!(index.rows("dirs").unwrap(), Some(0));
        let found = sweep(&index, &[]).unwrap();
        assert_eq!((found.dir_count, found.changed_count), (0, 0));
        assert!(found.stale());
    }

    /// Makes the saved scan at `file` a chain of `d` directories (ids 0 to
    /// `d - 1`, each the only child of the one before, named `d1`, `d2`
    /// ...), no files, rows in the writer's layout and keeping every
    /// promise [`checked`] holds them to (no bytes, each newest time the
    /// directories' one time): the tree a scan that deep writes.
    fn chain(file: &Path, d: u32) {
        let db = rusqlite::Connection::open(file).unwrap();
        db.execute_batch(&format!(
            "DELETE FROM files; DELETE FROM type_stats; \
             CREATE TEMP TABLE r AS SELECT * FROM dirs WHERE id = 0; \
             DELETE FROM dirs; \
             WITH RECURSIVE k(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM k WHERE i < {d} - 1) \
             INSERT INTO dirs (id, last_id, files_end, parent_id, depth, name, apparent, \
               allocated, cum_apparent, cum_allocated, cum_du_compatible, n_files, n_dirs, \
               mtime, ctime, max_mtime, dev, flags, errors) \
             SELECT i, {d} - 1, i, CASE WHEN i = 0 THEN NULL ELSE i - 1 END, i, \
               CASE WHEN i = 0 THEN (SELECT name FROM r) ELSE CAST('d' || i AS BLOB) END, \
               0, 0, 0, 0, 0, 0, {d} - 1 - i, \
               (SELECT mtime FROM r), (SELECT ctime FROM r), (SELECT mtime FROM r), \
               (SELECT dev FROM r), 0, NULL \
             FROM k; \
             UPDATE scan_meta SET value = {d} WHERE key = 'n_entries';"
        ))
        .unwrap();
    }

    /// `scans --check` of a chain of 10,000 directories holds one path and
    /// a chunk, not every ancestor's path: the paths its sweep holds at
    /// once take no more than the path it is at, the chunk's buffer (its
    /// bytes and the deepest path, doubled at most as it grows), and an
    /// entry a level and a directory of the chunk, where every ancestor's
    /// path, 300 MB here, once took 450 MB. The root reads as the scan
    /// found it; the chain, which is not on disk, as changed. The count is
    /// the sweep's own, of paths; what the pass over the rows before it
    /// holds is measured from outside, with the rest
    /// ([`p5_sec_11_a_deep_chains_check_is_measured_from_outside`]).
    #[test]
    fn p5_sec_11_a_deep_chain_is_checked_within_a_fixed_allocation() {
        let env = TestEnv::new();
        let root = tree(&env);
        let index = save(&root, &env.tmp_dir());
        let file = index.file().to_owned();
        drop(index);
        let d = 10_000u32;
        chain(&file, d);
        let index = Index::open(&file).unwrap();
        let found = checked(&index, &[]).unwrap();
        let (swept, held) = swept_from(&index, &[]).unwrap();
        assert_eq!(swept, found);
        assert_eq!(found.dir_count, u64::from(d));
        assert_eq!(found.changed_count, u64::from(d) - 1);
        assert_eq!(found.first_changed.as_deref(), Some(&*root.join("d1")));
        let deepest =
            root.as_os_str().len() + (1..d).map(|i| 1 + format!("d{i}").len()).sum::<usize>();
        let fixed = 2 * (CHUNK_BYTES + deepest)
            + deepest
            + usize::try_from(d).unwrap() * Ancestry::<()>::ENTRY_BYTES
            + CHUNK * std::mem::size_of::<Pending>();
        assert!(held <= fixed, "{held} bytes held, more than {fixed}");
        assert!(held > deepest, "{held}");
    }

    /// The index the sweep's child process reads.
    const SWEEP_INDEX: &str = "DUSCOPE_TEST_SWEEP_INDEX";

    /// P5-SEC-11: the same chain's `scans --check`, its memory measured
    /// from outside the code it measures, where the test above takes the
    /// sweep's own count: in a child process that does nothing else, the
    /// most it holds resident grows by less than 32 MiB across
    /// [`checked`], the pass over the rows and the sweep. It grows by
    /// about 140 bytes a level on a long chain, and a debug build's whole
    /// `scans --check` of this one by about 2.5 MiB (2.1 to 2.7 in four
    /// runs on Linux), where every ancestor's path held at once, about
    /// 300 MB here, would raise it past that.
    #[test]
    fn p5_sec_11_a_deep_chains_check_is_measured_from_outside() {
        if duscope_walk::peak_resident().is_none() {
            duscope_testkit::skip("this platform does not say how much memory a process held");
            return;
        }
        let env = TestEnv::new();
        let root = tree(&env);
        let index = save(&root, &env.tmp_dir());
        let file = index.file().to_owned();
        drop(index);
        chain(&file, 10_000);
        check_in_a_child(&env, &file);
    }

    /// Makes the saved scan at `file`, of an empty directory, hold `g`
    /// hard-link groups of two links each in its root, as a scan writes
    /// them: each later link names its group's first, which `hardlinks`
    /// holds, and the totals count each group once.
    fn hard_link_groups(file: &Path, g: u32) {
        let db = rusqlite::Connection::open(file).unwrap();
        db.execute_batch(&format!(
            "CREATE TEMP TABLE r AS SELECT * FROM dirs WHERE id = 0; \
             WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM k WHERE i < 2 * {g}) \
             INSERT INTO files (id, parent_id, name, apparent, allocated, charged, mtime, ctime, \
               nlink, kind, flags, ext) \
             SELECT i, 0, CAST('f' || i AS BLOB), 100, 4096, i % 2, (SELECT mtime FROM r), \
               (SELECT ctime FROM r), 2, 'file', CASE WHEN i % 2 = 0 THEN {later} ELSE 0 END, '' \
             FROM k; \
             WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM k WHERE i < 2 * {g}) \
             INSERT INTO shared_members (id, link_first, clone_first) \
             SELECT i, i - 1 + i % 2, NULL FROM k; \
             WITH RECURSIVE k(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM k WHERE n < {g}) \
             INSERT INTO hardlinks (dev, ino, first_id, nlink, seen) \
             SELECT (SELECT dev FROM r), 1000000 + n, 2 * n - 1, 2, 2 FROM k; \
             INSERT INTO type_stats (ext, n, allocated, apparent) \
             VALUES ('', {g}, {g} * 4096, {g} * 100); \
             UPDATE dirs SET last_id = 2 * {g}, files_end = 2 * {g}, n_files = 2 * {g}, \
               cum_apparent = apparent + {g} * 100, cum_allocated = allocated + {g} * 4096, \
               cum_du_compatible = allocated + {g} * 4096 WHERE id = 0; \
             UPDATE scan_meta SET value = 2 * {g} + 1 WHERE key = 'n_entries';",
            later = crate::index::LATER_LINK,
        ))
        .unwrap();
    }

    /// `scans --check` of 100,000 hard-link groups, measured from outside
    /// as the chain's is: the most the child holds resident grows by less
    /// than 32 MiB across [`checked`], which holds a map entry a group:
    /// about 55 bytes a group at the map's peak on 1,000,000 groups, and
    /// about 5 MiB (4.9 to 5.4 in three runs) for a debug build's whole
    /// `scans --check` of these (measured on Linux).
    #[test]
    fn p5_test_08a_hard_link_groups_check_is_measured_from_outside() {
        if duscope_walk::peak_resident().is_none() {
            duscope_testkit::skip("this platform does not say how much memory a process held");
            return;
        }
        let env = TestEnv::new();
        let root = env.work_dir().join("empty");
        fs::create_dir(&root).unwrap();
        let index = save(&root, &env.tmp_dir());
        let file = index.file().to_owned();
        drop(index);
        hard_link_groups(&file, 100_000);
        check_in_a_child(&env, &file);
    }

    /// Runs [`checked`] on the saved scan at `file` in a child process
    /// that does nothing else ([`p5_sec_11_the_check_in_a_child_process`]).
    fn check_in_a_child(env: &TestEnv, file: &Path) {
        let child = "check::tests::p5_sec_11_the_check_in_a_child_process";
        let out = env
            .command(std::env::current_exe().unwrap())
            .args(["--exact", child, "--ignored", "--test-threads", "1"])
            .env(SWEEP_INDEX, file)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains("1 passed"),
            "the child did not run: {stdout}"
        );
    }

    #[test]
    #[ignore = "run in a child process by the tests measured from outside"]
    fn p5_sec_11_the_check_in_a_child_process() {
        // `--ignored` runs (the platform job) reach it without its parent.
        let Some(file) = std::env::var_os(SWEEP_INDEX).map(PathBuf::from) else {
            return;
        };
        let index = Index::open(&file).unwrap();
        let before = duscope_walk::peak_resident().unwrap();
        let found = checked(&index, &[]).unwrap();
        let grew = duscope_walk::peak_resident()
            .unwrap()
            .saturating_sub(before);
        let dirs: i64 = index
            .db()
            .query_row("SELECT count(*) FROM dirs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(found.dir_count, dirs.cast_unsigned());
        assert!(grew < 32 << 20, "the check raised the peak by {grew} bytes");
    }

    /// A directory's name in `scans --check` is read to 1 KiB and refused
    /// one byte past it, as the reader refuses it: the check fails
    /// `index_corrupt` with nothing read from the tree.
    #[test]
    fn p5_sec_11_the_check_reads_a_name_to_1_kib_and_refuses_one_past_it() {
        let env = TestEnv::new();
        let root = tree(&env);
        for len in [1024usize, 1025] {
            let dir = env.tmp_dir().join(len.to_string());
            let index = save(&root, &dir);
            let file = index.file().to_owned();
            drop(index);
            let db = rusqlite::Connection::open(&file).unwrap();
            let id: u32 = db
                .query_row("SELECT id FROM dirs WHERE name = X'67'", [], |row| {
                    row.get(0)
                })
                .unwrap();
            db.execute(
                "UPDATE dirs SET name = ?1 WHERE id = ?2",
                rusqlite::params![vec![b'g'; len], id],
            )
            .unwrap();
            drop(db);
            let index = Index::open(&file).unwrap();
            match checked(&index, &[]) {
                Ok(found) => {
                    assert_eq!(len, 1024);
                    assert_eq!((found.dir_count, found.changed_count), (8, 1));
                }
                Err(crate::CoreError::IndexCorrupt { message, .. }) => {
                    assert_eq!(len, 1025);
                    assert_eq!(
                        message,
                        format!("dirs row {id}: its name takes 1025 bytes, more than 1024")
                    );
                }
                Err(e) => panic!("{e:?}"),
            }
        }
    }
}
