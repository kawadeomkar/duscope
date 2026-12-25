//! The bulk writer: a scan's index, written once, after the scan.
//!
//! The file is built as `scans/<id>.db.tmp-<pid>` beside its final name, with
//! no journal and no syncing while it is written. duscope creates it empty,
//! mode 0600, where no file was (`O_EXCL`), through `scans` opened without
//! following a link, and removes it the same way. `SQLite` opens that file:
//! by its descriptor on macOS, whatever is at its name by then; on Linux,
//! which has no such name for it, by its path, with every link refused and
//! the name looked at again before anything is written (`connect`). Just
//! before the rename the name must still hold that file. What someone who can
//! write in the index directory can still do to a save, SECURITY.md says
//! (Index files). The file holds the tables, then every row in one
//! transaction of prepared inserts, then the indexes, which cost less built
//! once than kept up to date row by row. The file is then synced and renamed
//! into place, so a crash or a kill leaves no `<id>.db`, only a temporary
//! file `scans --prune` removes. The rows come from the arena and its
//! roll-up, which numbered the entries and charged the hard links and clones
//! (DEV-36).
//!
//! A write can be stopped ([`IndexWriter::write_until`]): Ctrl-C, or an MCP
//! tool call cancelled or past its deadline, sets the flag the scan's walk
//! read. `SQLite`'s progress handler reads it inside every statement, the
//! rows and the indexes alike, and interrupts the statement once it is set;
//! the flag is read once more before the rename. A stopped write removes its
//! temporary file and leaves nothing.
//!
//! `SQLite` runs with its default page cache of about 2 MB and sorts each
//! index's keys through a file past that (`temp_store = FILE`), so a save
//! costs little more memory than the scan it follows. The file is `SQLite`'s
//! own, in the first of `SQLITE_TMPDIR`, `TMPDIR`, `/var/tmp`, `/usr/tmp`,
//! `/tmp` and the current directory that can be written; it is in no
//! directory while in use (`O_TMPFILE` on Linux where the filesystem allows,
//! otherwise unlinked as it is opened). If it cannot be created or written
//! the save is built again
//! with the sort in memory, so that a full temporary directory does not fail
//! it: a failed statement under `journal_mode = OFF` leaves the file
//! unusable, so the second build starts over.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fmt::Display;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use duscope_walk::{Attrs, Boundary, CheckedDir, DirId, FullAttrs, Skip};
use rusqlite::{Connection, ErrorCode, OpenFlags, Statement, Transaction, params};

use super::reader::{self, OPEN_DEADLINE};
use super::scanid::ScanId;
use super::schema_parts;
use crate::CoreError;
use crate::arena::{Arena, DirRec, EntryIdx};
use crate::query::kind_name;
use crate::rollup::RollUp;
use crate::rules::ext;

/// Flag bit 8 of `dirs.flags`: the directory is a firmlink into the Data
/// volume (`boundary = firmlink`), beside the eight bits of `Flags`
/// (DEV-64).
pub const FIRMLINK: u32 = 1 << 8;

/// Flag bit 9 of `dirs.flags`: the directory's totals are an upper bound,
/// since a file under it may share blocks with another that no clone id
/// names (DEV-68).
pub const UPPER_BOUND: u32 = 1 << 9;

/// Flag bit 10 of `dirs.flags`: the scan listed the directory but did not
/// enter it, because an exclude pattern matched it (DEV-68).
pub const EXCLUDED: u32 = 1 << 10;

/// Flag bit 11 of `dirs.flags`: the scan listed the directory but did not
/// enter it, because a cache rule matched it (`--exclude-caches`; DEV-68).
pub const EXCLUDED_CACHE: u32 = 1 << 11;

/// Flag bit 12 of `files.flags`: a later link of a hard-linked inode, whose
/// bytes, apparent ones included, count at its first link (DEV-68).
pub const LATER_LINK: u32 = 1 << 12;

/// Flag bit 13 of `dirs.flags`: the scan listed the directory but did not
/// enter it, because it is a container `--skip-containers` leaves out. It
/// is set beside [`EXCLUDED`], so the partial index `dirs_excluded` holds the
/// directory and a reader that knows no bit 13 reads it as excluded.
pub const SKIPPED_CONTAINERS: u32 = 1 << 13;

/// Flag bit 14 of `dirs.flags`: the scan listed the directory but did not
/// enter it, because it is an automount point the kernel had not mounted,
/// which entering would have mounted. It has no row in `scan_volumes`; a
/// reader that knows no bit 14 reads it as an empty directory it entered.
pub const AUTOMOUNT: u32 = 1 << 14;

/// What `scan_meta` records that the arena does not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanMeta {
    /// The scan's id, which names the file.
    pub scan_id: ScanId,
    /// The root, symbolic links resolved.
    pub root: Vec<u8>,
    /// The root as given.
    pub root_as_given: Vec<u8>,
    /// When the scan started, Unix nanoseconds.
    pub started_at: i64,
    /// When it finished.
    pub finished_at: i64,
    /// The scan's options as JSON, for a rescan.
    pub options: String,
    /// The operating system and its kernel or Darwin version.
    pub platform: String,
    /// The user id the scan ran as.
    pub scanning_uid: u32,
    /// The worker threads the walk ran.
    pub thread_count: u64,
    /// The size output shows by default: `allocated` or `apparent`.
    pub size_kind: &'static str,
    /// The size of the root's volume.
    pub volume_total: u64,
    /// The bytes free on it for an unprivileged user.
    pub volume_free: u64,
    /// For a root that is a mount point, the used bytes the scan did not
    /// find.
    pub unaccounted_bytes: Option<u64>,
    /// Directories and entries the scan could not read.
    pub error_count: u64,
    /// Entries that disappeared during the scan.
    pub vanished_count: u64,
    /// Files left out and directories not entered by the excludes.
    pub excluded_count: u64,
    /// Whether clones were to be counted on a filesystem without clone
    /// ids, which `--clones` asked of the scan warns about.
    pub clones_unavailable: bool,
    /// Whether an incremental rescan wrote the file.
    pub incremental: bool,
    /// The scan a rescan started from.
    pub parent_scan_id: Option<String>,
    /// `scan`, or `import:<format>`.
    pub source: String,
    /// The duscope version writing the file.
    pub tool_version: String,
}

/// How far past now a saved scan's times may lie, Unix nanoseconds: an
/// hour, for a clock a little ahead on the machine that wrote it.
pub const CLOCK_SKEW_NS: i64 = 3_600 * 1_000_000_000;

impl ScanMeta {
    /// Whether the scan is dated in the future: its start or its end past
    /// `now` by more than [`CLOCK_SKEW_NS`]. No clock that runs forward
    /// wrote such a file, and its date would make it the newest scan of
    /// its root, and too young to prune, for as long as the date lies
    /// ahead: such a scan is never the latest, and is pruned.
    pub fn in_the_future(&self, now: i64) -> bool {
        let ahead = now.saturating_add(CLOCK_SKEW_NS);
        self.started_at > ahead || self.finished_at > ahead
    }
}

/// The index file of scan `id` under the index directory `dir`.
pub fn index_path(dir: &Path, id: &ScanId) -> PathBuf {
    dir.join("scans").join(format!("{id}.db"))
}

/// Writes indexes.
#[derive(Debug)]
pub struct IndexWriter;

impl IndexWriter {
    /// Writes the index of a rolled-up arena under the index directory
    /// `dir` (`scans/<id>.db`, mode 0600 in a 0700 directory) and returns
    /// its id. On failure no file is left behind.
    pub fn write(
        arena: &Arena,
        rollup: &RollUp,
        meta: &ScanMeta,
        dir: &Path,
    ) -> Result<ScanId, CoreError> {
        IndexWriter::write_until(arena, rollup, meta, dir, &Arc::default())
    }

    /// [`IndexWriter::write`], stopped when `stop` is set: before it
    /// starts, inside any statement every 1,000 steps of `SQLite`'s
    /// machine, and once more before the rename. It then fails
    /// ([`CoreError::IndexWriteStopped`]) and leaves no file. Once the file
    /// has its name the write is done, and finishes whatever `stop` says.
    pub fn write_until(
        arena: &Arena,
        rollup: &RollUp,
        meta: &ScanMeta,
        dir: &Path,
        stop: &Arc<AtomicBool>,
    ) -> Result<ScanId, CoreError> {
        write_in(arena, rollup, meta, dir, stop, &|db, indexes| {
            db.execute_batch(indexes)
        })
    }
}

/// Steps of `SQLite`'s machine between looks at a write's stop flag: a few
/// microseconds of work, so a stop lands within a statement, and a look
/// costs one atomic load.
const PROGRESS_OPS: i32 = 1_000;

/// [`IndexWriter::write_until`], building the indexes with
/// `create_indexes`, which a test replaces to stop the write while they are
/// built.
fn write_in(
    arena: &Arena,
    rollup: &RollUp,
    meta: &ScanMeta,
    dir: &Path,
    stop: &Arc<AtomicBool>,
    create_indexes: &dyn Fn(&Connection, &str) -> rusqlite::Result<()>,
) -> Result<ScanId, CoreError> {
    write_between(arena, rollup, meta, dir, stop, create_indexes, &|_, _| ())
}

/// Where in a save [`write_between`] runs its seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The temporary file is created, and `SQLite` has not opened it.
    Created,
    /// The file is renamed into place, and `scans` is not synced.
    Renamed,
}

/// [`write_in`], `between` run at each [`Step`] with the temporary file's
/// path: a test's swap of what the save's paths name.
fn write_between(
    arena: &Arena,
    rollup: &RollUp,
    meta: &ScanMeta,
    dir: &Path,
    stop: &Arc<AtomicBool>,
    create_indexes: &dyn Fn(&Connection, &str) -> rusqlite::Result<()>,
    between: &dyn Fn(Step, &Path),
) -> Result<ScanId, CoreError> {
    let stopped = || stop.load(Ordering::Relaxed);
    if stopped() {
        return Err(CoreError::IndexWriteStopped);
    }
    // Refused before anything is made or written: a `scans` that is a link
    // leads outside the index directory.
    let scans = super::scans_dir(dir)?;
    let path = index_path(dir, &meta.scan_id);
    let fail = |e: &dyn Display| {
        if stopped() {
            CoreError::IndexWriteStopped
        } else {
            CoreError::IndexWrite {
                file: path.display().to_string(),
                message: e.to_string(),
            }
        }
    };
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&scans)
        .map_err(|e| fail(&e))?;
    // Every path of the save from here on is under the index directory made
    // canonical, `scans` and the file's name joined after it unresolved: an
    // index directory reached through a link (`--index-dir`, a cache
    // directory behind one, `/tmp` on macOS) still saves, while a link at any
    // component is refused, `scans` swapped for one since `scans_dir` looked
    // included: by `CheckedDir::open`, and by `SQLite` where it is handed the
    // path ([`connect_path`]).
    let scans = fs::canonicalize(dir).map_err(|e| fail(&e))?.join("scans");
    let name = format!("{}.db.tmp-{}", meta.scan_id, std::process::id());
    let tmp = scans.join(&name);
    // `scans` opened once, from `/` one component at a time without
    // following a link: the file is created, and removed after a failure,
    // through it, and the rename synced, never through what was put at
    // `scans` or above it since.
    let folder = CheckedDir::open(&scans).map_err(|e| fail(&e))?;
    let made = create_empty(&folder, &name).map_err(|e| fail(&e))?;
    between(Step::Created, &tmp);
    let written = write_file_until(arena, rollup, meta, &tmp, &made, stop, create_indexes)
        .map_err(|e| fail(&e))
        .and_then(|()| {
            kill_before_rename();
            if stopped() {
                return Err(CoreError::IndexWriteStopped);
            }
            // The scan is in the file duscope created, and that file is
            // still at the name the rename moves: else another put a file
            // or a link there, or at `scans`, and that is not saved. One
            // put there between this look and the rename is, as one put at
            // the scan's name after it would be.
            if !names(&tmp, &made) || made.metadata().map_or(true, |m| m.len() == 0) {
                return Err(fail(&replaced(&tmp)));
            }
            fs::rename(&tmp, scans.join(format!("{}.db", meta.scan_id))).map_err(|e| fail(&e))?;
            between(Step::Renamed, &tmp);
            // The rename itself is durable once the directory is synced:
            // through the `scans` opened above, as a FIFO put at its path
            // would hold an open of that.
            duscope_walk::sync_checked(&folder).map_err(|e| CoreError::IndexWrite {
                file: path.display().to_string(),
                message: e.to_string(),
            })
        });
    if written.is_err() {
        remove_own(&folder, &name, &made);
    }
    written.map(|()| meta.scan_id.clone())
}

/// Creates the temporary file `name`, empty, mode 0600 whatever the umask,
/// where nothing was (`O_CREAT|O_EXCL`), in the directory `folder`, `scans`
/// opened without following a link (`duscope_walk::CheckedDir`), through its
/// descriptor (`duscope_walk::create_checked`): wherever `scans` is, or
/// whatever is at its path, by now. The file a build has `SQLite` open
/// ([`connect`]), which takes an empty file as an empty database.
fn create_empty(folder: &CheckedDir, name: &str) -> std::io::Result<File> {
    duscope_walk::create_checked(folder, OsStr::new(name))
}

/// Whether `path` names `made` now, the file itself and not where a link
/// leads: the same device and inode.
fn names(path: &Path, made: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    matches!(
        (fs::symlink_metadata(path), made.metadata()),
        (Ok(named), Ok(held)) if (named.dev(), named.ino()) == (held.dev(), held.ino())
    )
}

/// Why a save whose temporary file at `tmp` is no longer its own fails.
fn replaced(tmp: &Path) -> String {
    format!(
        "its temporary file {} was replaced while the scan was written: another file, or a \
         symbolic link, was put at it or at a directory on the way to it",
        tmp.display()
    )
}

/// Removes the temporary file `name` from `folder`, the `scans` it was
/// created in ([`create_empty`]), through its descriptor, while the name is
/// still the file duscope created, `made` (the same device and inode,
/// `duscope_walk::unlink_checked`): never a link or another's file put in
/// its place, and never through a link put at `scans`. Where another put
/// one at the name, duscope's own file has lost it and goes with the
/// descriptor.
fn remove_own(folder: &CheckedDir, name: &str, made: &File) {
    use std::os::unix::fs::MetadataExt;
    if let Ok(held) = made.metadata() {
        let _ = duscope_walk::unlink_checked(
            folder,
            OsStr::new(name),
            (held.dev(), held.ino()),
            &mut 0,
        );
    }
}

/// `DUSCOPE_TEST_KILL_BEFORE_RENAME`, in a debug build: the process dies
/// between the write and the rename, by `SIGKILL`. Not by `abort`, which on
/// macOS leaves a crash report in the account's own
/// `~/Library/Logs/DiagnosticReports` whatever `HOME` says; a test must not
/// write there. `kill(1)` sends the signal, since this crate forbids the
/// `unsafe` a direct call needs. Should it not arrive, the process still ends
/// here, and the test reads the status as a failure.
fn kill_before_rename() {
    if cfg!(debug_assertions) && std::env::var_os("DUSCOPE_TEST_KILL_BEFORE_RENAME").is_some() {
        let pid = std::process::id().to_string();
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid])
            .status();
        std::thread::sleep(std::time::Duration::from_secs(10));
        std::process::exit(1);
    }
}

/// Builds the whole file at `tmp`, synced, ready to rename, building the
/// indexes with `create_indexes`, which a test replaces to fail: a sort
/// file on a full disk cannot be arranged portably.
#[cfg(test)]
fn write_file_with(
    arena: &Arena,
    rollup: &RollUp,
    meta: &ScanMeta,
    tmp: &Path,
    create_indexes: &dyn Fn(&Connection, &str) -> rusqlite::Result<()>,
) -> Result<(), String> {
    let (scans, name) = (
        tmp.parent().unwrap_or(tmp),
        tmp.file_name().unwrap_or_default(),
    );
    let folder = CheckedDir::open(scans).map_err(|e| e.to_string())?;
    let made = create_empty(&folder, &name.to_string_lossy()).map_err(|e| e.to_string())?;
    write_file_until(
        arena,
        rollup,
        meta,
        tmp,
        &made,
        &Arc::default(),
        create_indexes,
    )
}

/// Builds the whole file at `tmp`, `made` the file duscope created there,
/// synced, ready to rename, unless `stop` is set first; building the
/// indexes with `create_indexes`.
fn write_file_until(
    arena: &Arena,
    rollup: &RollUp,
    meta: &ScanMeta,
    tmp: &Path,
    made: &File,
    stop: &Arc<AtomicBool>,
    create_indexes: &dyn Fn(&Connection, &str) -> rusqlite::Result<()>,
) -> Result<(), String> {
    let db = connect(tmp, made, "FILE")?;
    match build(arena, rollup, meta, db, stop, create_indexes) {
        // A stopped build fails as it can; it is not built again.
        Err(Failure::SortFile(cause)) if !stop.load(Ordering::Relaxed) => {
            log::warn!(
                "building the indexes failed ({cause}): building the file again with the sort in memory"
            );
            // Emptied through its descriptor, not made again by its path:
            // an empty file is a new database to `SQLite`.
            made.set_len(0).map_err(|e| e.to_string())?;
            let db = connect(tmp, made, "MEMORY")?;
            build(arena, rollup, meta, db, stop, create_indexes).map_err(Failure::into_message)?;
        }
        built => built.map_err(Failure::into_message)?,
    }
    // The file duscope created, through its descriptor, never what the
    // path names now.
    made.sync_all().map_err(|e| e.to_string())
}

/// What a build's progress handler does: whether `stop` is set, which
/// interrupts the statement running (`SQLITE_INTERRUPT`).
///
/// `DUSCOPE_TEST_SLOW_WRITE_MS`, in a debug build: the handler's first
/// call, in the first statement that runs [`PROGRESS_OPS`] steps (the
/// file rows of a tree of forty files do; twenty do not), waits that many
/// milliseconds first, or until `stop` is set, so that a test can stop a
/// write under way.
fn until_stopped(stop: &Arc<AtomicBool>) -> impl FnMut() -> bool + Send + 'static {
    let stop = Arc::clone(stop);
    let mut slow = cfg!(debug_assertions)
        .then(|| std::env::var("DUSCOPE_TEST_SLOW_WRITE_MS").ok())
        .flatten()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis);
    move || {
        if let Some(wait) = slow.take() {
            let started = Instant::now();
            while started.elapsed() < wait && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        stop.load(Ordering::Relaxed)
    }
}

/// Why a build of the file failed.
enum Failure {
    /// Building the indexes failed in a way their temporary sort file can:
    /// it could not be created (`SQLITE_CANTOPEN`), no directory would take
    /// it (`SQLITE_IOERR_GETTEMPPATH`), its name did not fit (`SQLITE_ERROR`,
    /// see [`from_sort_file`]), or it could not be written (`SQLITE_FULL`,
    /// `SQLITE_IOERR_WRITE`). The index file itself can fail the same ways,
    /// which a second build then reports: nothing tells the two apart, so
    /// this names what the failure may be, not what it is.
    SortFile(String),
    /// Anything else.
    Other(String),
}

impl Failure {
    fn into_message(self) -> String {
        match self {
            Failure::SortFile(message) | Failure::Other(message) => message,
        }
    }
}

/// Whether `error`, from building the indexes, is one their temporary sort
/// file can cause. A corrupt page or running out of memory is not, and
/// sorting in memory would not help it. A bare `SQLITE_ERROR` is: `SQLite`
/// builds a temporary file's name in 512 bytes and returns that code when a
/// directory's path leaves no room for it (`unixGetTempname`). Elsewhere the
/// code means a wrong statement, and these are this crate's own on a new
/// file; were one wrong, the second build would report it.
fn from_sort_file(error: &rusqlite::Error) -> bool {
    let rusqlite::Error::SqliteFailure(failure, _) = error else {
        return false;
    };
    failure.extended_code == rusqlite::ffi::SQLITE_ERROR
        || matches!(
            failure.code,
            ErrorCode::DiskFull | ErrorCode::CannotOpen | ErrorCode::SystemIoFailure
        )
}

/// One build of the whole file `db` has open, the empty file duscope created
/// ([`create_empty`], [`connect`]). Its statements stop once `stop` is set.
fn build(
    arena: &Arena,
    rollup: &RollUp,
    meta: &ScanMeta,
    mut db: Connection,
    stop: &Arc<AtomicBool>,
    create_indexes: &dyn Fn(&Connection, &str) -> rusqlite::Result<()>,
) -> Result<(), Failure> {
    let other = |e: &dyn Display| Failure::Other(e.to_string());
    db.progress_handler(PROGRESS_OPS, Some(until_stopped(stop)))
        .map_err(|e| other(&e))?;
    let (tables, indexes) = schema_parts();
    let tx = db.transaction().map_err(|e| other(&e))?;
    tx.execute_batch(tables).map_err(|e| other(&e))?;
    rows(&tx, arena, rollup, meta).map_err(|e| other(&e))?;
    tx.commit().map_err(|e| other(&e))?;
    create_indexes(&db, indexes).map_err(|e| {
        if from_sort_file(&e) {
            Failure::SortFile(e.to_string())
        } else {
            other(&e)
        }
    })?;
    db.close().map_err(|(_, e)| other(&e))
}

/// `SQLite`'s connection to `made`, the temporary file duscope created at
/// `tmp` ([`create_empty`]), ready to build in ([`ready`]).
///
/// Where the platform names an open file in a way `SQLite` opens as it is
/// (macOS's `/dev/fd/N`, [`duscope_walk::descriptor_path`]), `SQLite` opens
/// that name, so it opens `made` whatever `tmp` names by now, and looks for a
/// journal beside that name, where there is none. It takes no locks
/// (`unix-none`): no one else has the file, and where a volume has no
/// `fcntl` locks `SQLite` would make a lock file beside the name, which
/// fails there. Where the platform names none (Linux), `SQLite` opens `tmp`
/// ([`connect_path`]).
fn connect(tmp: &Path, made: &File, temp_store: &str) -> Result<Connection, String> {
    let named = duscope_walk::descriptor_path(made)
        .map_err(|e| format!("the system did not name the temporary file it made ({e})"))?;
    match named {
        Some(name) => reader::tried(reader::NAME_TRIES, || open(&name, "unix-none"))
            .and_then(|db| ready(db, temp_store))
            .map_err(|e| match e.sqlite_error() {
                // Never the name it was handed, `/dev/fd/N`.
                Some(error) => rusqlite::ffi::code_to_str(error.extended_code).to_owned(),
                None => e.to_string(),
            }),
        None => connect_path(tmp, made, temp_store, OPEN_DEADLINE, &reader::PARKED),
    }
}

/// [`connect`] where `SQLite` is handed the path: `tmp`, under the index
/// directory made canonical ([`write_between`]), so an honest link above it
/// is no component and any link is refused. What else may be there by now is
/// not written: the open, which a FIFO would hold until a writer comes, is
/// given up at `deadline`, as a reader's is ([`reader::in_time`]), and before
/// `SQLite` runs a statement, which reads the file and a journal beside it,
/// `tmp` must still name `made`. Another's file put there for the open alone,
/// and `made` put back before that look, passes it. The setup ([`ready`]),
/// whose first statement looks for that journal, which a FIFO there would
/// hold, is given up at `deadline` too: a save waits twice `deadline` here
/// at most, and a setup given up stays parked with its connection.
fn connect_path(
    tmp: &Path,
    made: &File,
    temp_store: &str,
    deadline: Duration,
    parked: &'static reader::Parked,
) -> Result<Connection, String> {
    let path = tmp.to_path_buf();
    let opened = reader::in_time(deadline, parked, move || open(&path, "unix"))?;
    let db = opened.map_err(|e| match e.sqlite_error() {
        Some(error) if error.extended_code == rusqlite::ffi::SQLITE_CANTOPEN_SYMLINK => format!(
            "its temporary file {} was not opened: a symbolic link, not followed, was put at \
             it or at a directory on the way to it",
            tmp.display()
        ),
        _ => e.to_string(),
    })?;
    if !names(tmp, made) {
        return Err(replaced(tmp));
    }
    let temp_store = temp_store.to_owned();
    reader::in_time(deadline, parked, move || ready(db, &temp_store))?.map_err(|e| e.to_string())
}

/// `SQLite`'s open of the temporary file by `name`, on its `vfs`: read and
/// write, never created (`SQLITE_OPEN_CREATE` left out), so a file removed
/// from the path is not made again, as `SQLite` would make it, 0644 less the
/// umask; and with no symbolic link followed at any component of `name`
/// (`SQLITE_OPEN_NOFOLLOW`).
fn open(name: &Path, vfs: &str) -> rusqlite::Result<Connection> {
    Connection::open_with_flags_and_vfs(
        name,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        vfs,
    )
}

/// `db` set up to build in, `SQLite`'s sort spilling as `temp_store` says:
/// `FILE`, or `MEMORY` to keep it in memory. The locking mode comes before
/// the first statement that reads the file, which then keeps it locked, so
/// `SQLite` looks for a journal once, here, and never again.
fn ready(db: Connection, temp_store: &str) -> rusqlite::Result<Connection> {
    db.execute_batch(&format!(
        "PRAGMA page_size = 4096; PRAGMA locking_mode = EXCLUSIVE; PRAGMA journal_mode = OFF; \
         PRAGMA synchronous = OFF; PRAGMA temp_store = {temp_store};"
    ))?;
    Ok(db)
}

/// Every row of the index.
fn rows(
    tx: &Transaction<'_>,
    arena: &Arena,
    rollup: &RollUp,
    meta: &ScanMeta,
) -> rusqlite::Result<()> {
    meta_rows(tx, arena, rollup, meta)?;
    volume_rows(tx, arena)?;
    entry_rows(tx, arena, rollup, meta)?;
    let charges = rollup.charges();
    let first = |members: &[EntryIdx]| {
        members
            .iter()
            .map(|&e| rollup.id_of(e))
            .min()
            .unwrap_or_default()
    };
    // Each member's groups, for shared_members: (link_first, clone_first).
    let mut members: BTreeMap<u32, (Option<u32>, Option<u32>)> = BTreeMap::new();
    let mut link = tx.prepare("INSERT INTO hardlinks VALUES (?1, ?2, ?3, ?4, ?5)")?;
    for group in charges.hardlinks(arena) {
        let lowest = first(&group.sites);
        for &site in &group.sites {
            members.entry(rollup.id_of(site)).or_default().0 = Some(lowest);
        }
        link.execute(params![
            signed(group.dev),
            signed(group.ino),
            first(&group.sites),
            group.nlink,
            count(group.sites.len()),
        ])?;
    }
    let mut clone = tx.prepare("INSERT INTO clones VALUES (?1, ?2, ?3)")?;
    for group in charges.clones(arena) {
        let lowest = first(&group.members);
        for &member in &group.members {
            members.entry(rollup.id_of(member)).or_default().1 = Some(lowest);
        }
        clone.execute(params![
            signed(group.dev),
            signed(group.clone_id),
            first(&group.members)
        ])?;
    }
    let mut member = tx.prepare("INSERT INTO shared_members VALUES (?1, ?2, ?3)")?;
    for (id, (link_first, clone_first)) in members {
        member.execute(params![id, link_first, clone_first])?;
    }
    let mut error = tx.prepare("INSERT OR IGNORE INTO scan_errors VALUES (?1, ?2, ?3)")?;
    for e in arena.errors() {
        if arena.has_dir(e.dir) {
            let dir = rollup.id_of(EntryIdx::from_raw(arena.dir(e.dir).entry));
            error.execute(params![dir, e.name.as_bytes(), e.errno])?;
        }
    }
    Ok(())
}

/// `scan_meta`: the keys after `index_version`, which the DDL writes.
fn meta_rows(
    tx: &Transaction<'_>,
    arena: &Arena,
    rollup: &RollUp,
    meta: &ScanMeta,
) -> rusqlite::Result<()> {
    let mut row = tx.prepare("INSERT INTO scan_meta VALUES (?1, ?2)")?;
    let attrs = match arena.attrs() {
        Attrs::Basic => "basic",
        Attrs::Full => "full",
    };
    row.execute(params!["scan_id", meta.scan_id.as_str()])?;
    row.execute(params!["root", meta.root])?;
    row.execute(params!["root_as_given", meta.root_as_given])?;
    row.execute(params!["started_at", meta.started_at])?;
    row.execute(params!["finished_at", meta.finished_at])?;
    row.execute(params!["attrs", attrs])?;
    row.execute(params!["options", meta.options])?;
    row.execute(params!["platform", meta.platform])?;
    row.execute(params!["scanning_uid", meta.scanning_uid])?;
    row.execute(params!["thread_count", signed(meta.thread_count)])?;
    row.execute(params!["size_kind", meta.size_kind])?;
    row.execute(params!["volume_total", signed(meta.volume_total)])?;
    row.execute(params!["volume_free", signed(meta.volume_free)])?;
    row.execute(params![
        "unaccounted_bytes",
        meta.unaccounted_bytes.map(signed)
    ])?;
    row.execute(params!["error_count", signed(meta.error_count)])?;
    row.execute(params!["vanished_count", signed(meta.vanished_count)])?;
    row.execute(params!["excluded_count", signed(meta.excluded_count)])?;
    row.execute(params!["clones_unavailable", meta.clones_unavailable])?;
    row.execute(params!["n_entries", count(rollup.len())])?;
    row.execute(params!["incremental", meta.incremental])?;
    row.execute(params!["parent_scan_id", meta.parent_scan_id])?;
    row.execute(params!["source", meta.source])?;
    row.execute(params!["tool_version", meta.tool_version])?;
    row.execute(params!["sibling_order", "bytewise"])?;
    Ok(())
}

/// `scan_volumes`: every volume the walk met, each entered one with its
/// place in its `FSEvents` history where the platform keeps one (macOS),
/// and what its filesystem uses where the platform read it.
fn volume_rows(tx: &Transaction<'_>, arena: &Arena) -> rusqlite::Result<()> {
    let mut row = tx.prepare(
        "INSERT INTO scan_volumes VALUES \
         (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
    )?;
    for v in arena.volumes() {
        let mark = v.fsevents.as_ref();
        row.execute(params![
            signed(v.dev),
            signed(v.mnt_id),
            v.mount_point.as_os_str().as_encoded_bytes(),
            v.fs_type,
            v.read_only,
            v.entered(),
            v.reason.map(Skip::as_str),
            v.case_sensitive,
            v.normalization.as_str(),
            mark.map(|m| m.uuid.as_str()),
            mark.map(|m| signed(m.event_id)),
            mark.map(|m| m.os_build.as_str()),
            signed(v.total_bytes),
            signed(v.free_bytes),
            v.options.join(","),
            v.used_bytes.map(signed),
        ])?;
    }
    Ok(())
}

/// One extension's tally for `type_stats`, its sizes summed as the
/// roll-up sums a directory's: a sum past 2^64 - 1 stays there, so that
/// the table and the totals agree on a tree of sparse files that large.
#[derive(Default)]
struct Tally {
    n: u64,
    allocated: u64,
    apparent: u64,
}

impl Tally {
    /// Counts a file of `apparent` bytes, and its `allocated` bytes where
    /// it is charged with them.
    fn add(&mut self, apparent: u64, allocated: Option<u64>) {
        self.n = self.n.saturating_add(1);
        self.apparent = self.apparent.saturating_add(apparent);
        if let Some(allocated) = allocated {
            self.allocated = self.allocated.saturating_add(allocated);
        }
    }
}

/// `dirs`, `files` and `type_stats`, in pre-order.
fn entry_rows(
    tx: &Transaction<'_>,
    arena: &Arena,
    rollup: &RollUp,
    meta: &ScanMeta,
) -> rusqlite::Result<()> {
    let mut dir_row = tx.prepare(
        "INSERT INTO dirs VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, \
         ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24)",
    )?;
    let mut file_row = tx.prepare(
        "INSERT INTO files VALUES \
         (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
    )?;
    let charges = rollup.charges();
    // The device and the boundary of each directory where one starts.
    let crossings: HashMap<EntryIdx, (u64, Boundary)> = arena
        .crossings()
        .iter()
        .map(|c| (c.entry, (c.dev, c.boundary)))
        .collect();
    let mut devs: HashMap<DirId, u64> = HashMap::new();
    let mut types: HashMap<String, Tally> = HashMap::new();
    for (id, idx) in rollup.preorder().enumerate() {
        let id = u32::try_from(id).unwrap_or(u32::MAX);
        let view = arena.entry(idx);
        let parent =
            (id != 0).then(|| rollup.id_of(EntryIdx::from_raw(arena.dir(view.parent).entry)));
        if let Some(dir) = view.dir {
            let crossing = crossings.get(&idx);
            let dev = crossing.map_or_else(
                || {
                    devs.get(&view.parent)
                        .copied()
                        .unwrap_or(arena.root_volume().0)
                },
                |&(dev, _)| dev,
            );
            devs.insert(dir, dev);
            let firmlink = crossing.is_some_and(|&(_, b)| b == Boundary::Firmlink);
            let flags = dir_flags(arena, dir, view.flags.bits(), firmlink);
            let rec = arena.dir(dir);
            let name = if id == 0 { &meta.root[..] } else { view.name };
            insert_dir(
                &mut dir_row,
                &DirRow {
                    id,
                    last_id: rec.last_id,
                    files_end: rec.files_end,
                    parent,
                    depth: rec.depth,
                    name,
                    apparent: view.apparent,
                    allocated: view.allocated,
                    cum_apparent: rec.cum_apparent,
                    cum_allocated: rec.cum_allocated,
                    cum_du_compatible: charges.du_compatible(arena, dir),
                    n_files: rec.n_files,
                    n_dirs: rec.n_dirs,
                    mtime: view.mtime_ns,
                    ctime: view.ctime_ns,
                    max_mtime: rec.max_mtime_ns,
                    dev,
                    flags,
                    errors: arena.unreadable().get(&dir).copied(),
                    full: arena.full(idx),
                },
            )?;
            continue;
        }
        let full = arena.full(idx);
        let is_charged = charges.charged(idx);
        let later_link = charges.linked_away(idx);
        let suffix = ext(view.name);
        // Counted as the totals count: a hard link once, a clone's bytes on
        // disk once and its apparent bytes at every member.
        if !later_link {
            let tally = types.entry(suffix.clone()).or_default();
            tally.add(view.apparent, is_charged.then_some(view.allocated));
        }
        file_row.execute(params![
            id,
            parent.unwrap_or(0),
            view.name,
            signed(view.apparent),
            signed(view.allocated),
            is_charged,
            view.mtime_ns,
            view.ctime_ns,
            full.map(|f| f.atime_ns),
            full.and_then(|f| f.btime_ns),
            full.map(|f| f.mode),
            full.map(|f| f.uid),
            full.map(|f| f.gid),
            view.nlink,
            kind_name(view.kind),
            view.flags.bits() | if later_link { LATER_LINK } else { 0 },
            suffix,
        ])?;
    }
    type_rows(tx, &types)
}

/// A directory's `flags`: its storage flags (`own`), then the bits the
/// index adds: a firmlink, totals that are an upper bound, an automount
/// point not entered, and an exclude that kept the scan out.
fn dir_flags(arena: &Arena, dir: DirId, own: u32, firmlink: bool) -> u32 {
    let mut flags = own;
    if firmlink {
        flags |= FIRMLINK;
    }
    let rec = arena.dir(dir);
    if rec.flags & DirRec::UPPER_BOUND != 0 {
        flags |= UPPER_BOUND;
    }
    if rec.flags & DirRec::AUTOMOUNT != 0 {
        flags |= AUTOMOUNT;
    }
    match arena.skipped().get(&dir) {
        Some(Skip::Excluded) => flags |= EXCLUDED,
        Some(Skip::ExcludedCache) => flags |= EXCLUDED_CACHE,
        Some(Skip::Containers) => flags |= EXCLUDED | SKIPPED_CONTAINERS,
        _ => {}
    }
    flags
}

/// `type_stats`: each extension's tally.
fn type_rows(tx: &Transaction<'_>, types: &HashMap<String, Tally>) -> rusqlite::Result<()> {
    let mut row = tx.prepare("INSERT INTO type_stats VALUES (?1, ?2, ?3, ?4)")?;
    for (suffix, t) in types {
        row.execute(params![
            suffix,
            signed(t.n),
            signed(t.allocated),
            signed(t.apparent)
        ])?;
    }
    Ok(())
}

/// A `dirs` row.
struct DirRow<'a> {
    id: u32,
    last_id: u32,
    files_end: u32,
    parent: Option<u32>,
    depth: u16,
    name: &'a [u8],
    apparent: u64,
    allocated: u64,
    cum_apparent: u64,
    cum_allocated: u64,
    cum_du_compatible: u64,
    n_files: u32,
    n_dirs: u32,
    mtime: i64,
    ctime: i64,
    max_mtime: i64,
    dev: u64,
    flags: u32,
    errors: Option<i32>,
    /// The attributes `--attrs full` collected.
    full: Option<FullAttrs>,
}

fn insert_dir(stmt: &mut Statement<'_>, r: &DirRow<'_>) -> rusqlite::Result<usize> {
    stmt.execute(params![
        r.id,
        r.last_id,
        r.files_end,
        r.parent,
        r.depth,
        r.name,
        signed(r.apparent),
        signed(r.allocated),
        signed(r.cum_apparent),
        signed(r.cum_allocated),
        signed(r.cum_du_compatible),
        r.n_files,
        r.n_dirs,
        r.mtime,
        r.ctime,
        r.max_mtime,
        signed(r.dev),
        r.flags,
        r.errors,
        r.full.map(|f| f.atime_ns),
        r.full.and_then(|f| f.btime_ns),
        r.full.map(|f| f.mode),
        r.full.map(|f| f.uid),
        r.full.map(|f| f.gid),
    ])
}

/// A count, as the index's signed 64-bit integer.
fn count(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// An unsigned 64-bit value as the index stores it: the signed integer with
/// the same bits (`docs/index-format.md`, Conventions).
#[allow(clippy::cast_possible_wrap)]
fn signed(value: u64) -> i64 {
    value as i64
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) mod totals;
