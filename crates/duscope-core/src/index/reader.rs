//! The reader: a saved scan, opened read-only, as a [`TreeView`].
//!
//! An index is opened through a `mode=ro&immutable=1` URI: snapshots are
//! never edited, so the read takes no locks and reads no journal, and with
//! `SQLITE_DBCONFIG_DEFENSIVE` and untrusted schema nothing in the file can
//! change it or run outside plain reads. Any index file may have been made
//! by someone else (SECURITY.md), so its views and triggers are switched
//! off rather than trusted, and a schema no duscope writes is refused: a
//! virtual table, a statement longer than 4 KiB, or more than 256
//! objects, where loading stops early. What each object is comes from
//! `SQLite`'s own reading of the schema, never from its text, and no
//! virtual table is connected to find out. The version is checked first:
//! a reader opens every minor of its major and refuses the others;
//! `tool_version` must name a duscope version. Then each table of the
//! layout must have the shape the writer gives it, before a row of it is
//! read: each column of the writer's as declared and never generated, `id`
//! the rowid where it is the key, and any column added plain and nullable,
//! as a later minor adds one. Every statement then runs under a budget of
//! steps drawn from the pages the file holds on disk (`Budget`), so that a
//! file whose pages lead back to one another fails a read instead of
//! holding it.
//!
//! The format promises no secondary index, so the queries name one only
//! where the file has it: the size index, `files_allocated`, which the
//! plans walk for the largest files ([`crate::query::plan`]), is looked up
//! once at open (`Index::size_index`), and a file without one usable is
//! read from its tables, answering alike, only more slowly. So is
//! `dirs_parent_name`, which finds a directory's subdirectories and a name
//! in a directory (`has_parent_index`): without it, they are read from
//! sibling to sibling, still in time linear in what is read, never by a
//! pass over the rest of `dirs` for each directory. A file never carries
//! `SQLite`'s statistics (`sqlite_stat1` and the others), which would move
//! the planner off an index, so one that does is refused.
//!
//! Entries are read in blocks of 256 ids, a query for each table, and the
//! 32 blocks used last are kept: a query that walks the ids in
//! order reads each block once, and one that climbs from an entry to the
//! root finds the ancestors' blocks again. What they hold is bounded by
//! bytes too, since a file can share one overflow chain among many names
//! at little cost on disk: a value read is at most 64 KiB once the file
//! has opened, a block of names at most 4 MiB, and the blocks kept and the
//! entries read alone 16 MiB of names each. Paths and subdirectories come
//! from the nodes, as the trait's defaults read them. A pass over a subtree
//! that needs only some of its rows (`caches`: every directory, and the
//! files of a few names) reads them from each table apart instead, in id
//! order, a page at a time (`Index::dirs_in`, `Index::files_named`), each
//! row held to the layout as a block's is. A read that keeps every row it
//! reads (the volumes, the errors) holds no more bytes than the file does
//! (`Kept`), so a file whose pages give the same rows again and again is
//! refused at its size, not at its step budget.
//!
//! The queries' views cannot return errors, so a read that fails after the
//! file opened is kept and the entry reads as empty; the verb asks
//! [`Index::failure`] once its query is done. A row whose ids break the
//! layout, which a walk of the tree would follow for ever, fails its read
//! (`dir_ids`, `file_ids`), and so does an id below `n_entries` that
//! neither table holds. Once a read has failed, every entry reads as empty
//! without a query and the walks over ids stop ([`crate::query::ids`]). A
//! walk down the tree holds each directory's children to the layout as it
//! lists them, so that it reads each entry once ([`crate::query::children`],
//! [`crate::query::Subtree`]). An `n_entries` past the highest id + 1 is
//! refused at open, from the two tables' keys.
//!
//! So a saved index whose rows break the layout never makes a verb read for
//! ever; a verb that reads a damaged row fails `index_corrupt`; a verb that
//! does not may answer from the rows it read, with no warning. Only `scans
//! --check` holds every row to the layout ([`crate::check`]): the check is
//! a pass over both tables, which at open would cost more than the query it
//! came before.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::time::Duration;

use duscope_walk::{AtimeUpdates, Attrs, Flags, Kind};
use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::trace::{StmtRef, TraceEvent, TraceEventCodes};
use rusqlite::types::{FromSql, FromSqlResult, Value, ValueRef};
use rusqlite::{Connection, OpenFlags, OptionalExtension, PrepFlags, Row, Statement};
use unicode_normalization::UnicodeNormalization;

use super::SCHEMA;
use super::scanid::ScanId;
use super::writer::{
    AUTOMOUNT, EXCLUDED, EXCLUDED_CACHE, LATER_LINK, SKIPPED_CONTAINERS, ScanMeta, UPPER_BOUND,
};
use crate::CoreError;
use crate::arena::CTIME_UNKNOWN;
use crate::query::{Dataless, Node, TreeView, abs_path};

/// The major version of the index this build reads.
const MAJOR: u32 = 3;

/// The longest statement the connection parses, the schema's included: an
/// index's longest, `dirs`' `CREATE TABLE`, is under 1 KiB, and the
/// reader's own are under 2 KiB. The parser stops at this many bytes, so
/// no object of a schema costs more to load than a statement this long.
const SQL_LENGTH: i32 = 4 * 1024;

/// The longest string or BLOB the open reads of `scan_meta`, whose
/// `options` record a scan's patterns: tens of KiB, where a person gives
/// many.
const VALUE_LENGTH: i32 = 1_000_000;

/// The longest string or BLOB the connection reads otherwise, the schema
/// as it loads included: the root's row, which holds the root's whole
/// path (`PATH_MAX` is 4,096 bytes on Linux, its NUL included), and every
/// other name, which is held to [`NAME_BYTES`] where it is decoded.
/// `scan_meta` and `scan_volumes`, whose options and mount points can be
/// longer, are read under [`VALUE_LENGTH`] ([`long_values`]). An import
/// refuses a root whose path, as the root's row would hold it, is longer
/// ([`crate::interchange::import`]).
pub(crate) const NAME_LENGTH: i32 = 4 * 1024;

/// The longest name a row below the root holds, in `dirs`, `files` or
/// `scan_errors`: Linux's `NAME_MAX` is 255 bytes and FUSE's 1,024, and a
/// macOS name reaches 765 bytes of UTF-8 where a volume counts 255 UTF-16
/// units, under the 1,024 of its `struct dirent`. A longer one is refused
/// where it is decoded ([`name_of`], [`error_name`]). With pages of
/// [`LEAST_PAGE_SIZE`] or more, a `dirs` row the writer makes then never
/// overflows its page (it is under 1.3 KB; a table's page keeps 4,061
/// bytes of a row), so the names a path is built from cost the file their
/// own bytes. A crafted row can: the root's, with a path of 4 KiB, or one
/// with a column the file adds. A row that can overflow still keeps its
/// first 489 bytes in its page (`SQLite`'s
/// least local payload at 4 KiB pages): a `scan_errors` row, or an index's,
/// whose pages keep 1,002 bytes of a row, and a `files` row whose `kind`
/// and `ext` are long. Rows sharing one overflow chain then cost the file
/// about half the bytes of each name they read back at least, and the
/// reads that keep them count what they read ([`Kept`], the caches' byte
/// caps), not what the file holds. An import refuses a longer name
/// ([`crate::interchange::import`]).
pub(crate) const NAME_BYTES: usize = 1024;

/// The smallest page an index is read with: `SQLite`'s default, which
/// the writer sets, whatever default the `SQLite` it is built with has. At
/// 512-byte pages a
/// name of [`NAME_BYTES`] overflows its page, and rows can share a chain.
const LEAST_PAGE_SIZE: u64 = 4096;

/// The most rows of `scan_meta` an open reads: the format has 25 keys,
/// and a later minor may add more.
const META_ROWS: usize = 64;

/// The most bytes of `scan_meta`'s keys and values an open reads: twice
/// the longest value.
const META_BYTES: usize = 2 << 20;

/// The most objects (tables, indexes, views and triggers) a schema may
/// have: an index has about 20.
const SCHEMA_OBJECTS: usize = 256;

/// How often, in virtual machine steps, the progress handler counts while
/// the schema loads.
const STEPS_PER_CALL: i32 = 100;

/// The progress handler's calls the schema may take to load, and then to
/// count, at [`STEPS_PER_CALL`] steps each: loading takes 7 steps a row,
/// so [`SCHEMA_OBJECTS`] objects load in 18 calls, and a schema of more
/// than about 300 rows is stopped while it loads, whether its statements
/// parse or not (`SQLite` goes on loading past one that fails).
const SCHEMA_CALLS: u32 = 20;

/// The steps a statement may take for each page the file holds
/// ([`Budget`]): a statement that reads every row of every table, and
/// looks another up for each, takes a few thousand a page (`PRAGMA
/// quick_check`, the heaviest, 1,900 on the flat bench tree, T3).
const PAGE_STEPS: u64 = 1 << 16;

/// The fewest steps a statement may take, however few pages the file holds.
const LEAST_STEPS: u64 = 1 << 20;

/// The most steps a statement may take, whatever the file: 2^35, about
/// 34 billion, against the 6 billion `PRAGMA quick_check`, the heaviest
/// statement, would take on the largest scan the arena holds (30 steps an
/// entry on the bench trees T2 and T3, about 200 million entries), and
/// 1.5 billion on one of 50 million, an index of a few GB.
const CEILING_STEPS: u64 = 1 << 35;

/// How many times more pages than its blocks on disk hold a file may claim
/// before the data it holds is asked ([`budget_pages`]). A filesystem that
/// compresses an honest index takes 2 to 3.6 times fewer blocks than its
/// pages (as measured on the bench tree T2's index, records of 64 and 128 KiB
/// and the file whole, with zlib and lzma standing for lz4 and zstd), so 8
/// leaves more than twice that before an honest file is asked, and the
/// one that is reads in full once its data say so. It bounds what a
/// sparse file's few blocks earn: 8 pages for each they hold.
const COMPRESSION: u64 = 8;

/// The share of the pages it claims that a file's data must fill, at
/// least, where its blocks on disk hold fewer than an eighth of them
/// ([`COMPRESSION`]), or it is refused at open ([`budget_pages`]): a half.
/// A file whose blocks hold an eighth or more is not asked, and is read
/// with its claim, up to [`COMPRESSION`] times the pages its blocks hold.
/// `SQLite` writes every page of a file whole, so an honest index is data
/// from end to end but for one page, the lock page at 1 GiB, which no page
/// is written to; and a filesystem that cannot tell, or reports the data
/// late, gives the whole file or no data at all, never a part. A file whose
/// length claims twice what it holds is one no scan wrote.
const HELD_SHARE: u64 = 2;

/// The most memory `SQLite` may hold in the process, from an index's first
/// connection on (`PRAGMA hard_heap_limit`, [`harden`]): 256 MiB, the
/// sandbox's figure, for every read of a saved scan. A read that needs
/// more fails `index_corrupt`, saying so ([`read_error`]); the limit is the
/// process's, lowers and never raises, so it holds every later use of
/// `SQLite` in the process too: the save that follows a rescan's read, and
/// every save and query in `duscope mcp`.
pub(crate) const HEAP_LIMIT: i64 = 256 << 20;

/// How often, in steps of the statement under way, [`Budget`] counts.
const BUDGET_STEPS: i32 = 1024;

/// How long duscope waits for `SQLite`'s open of a saved scan
/// ([`connect_held`]), or of the file a save writes where it opens the path
/// (`writer.rs` `connect_path`), and again for that file's setup: 10
/// seconds. An honest open takes well under a
/// millisecond, and one of a disk spinning up or a network mount slow to
/// answer a few seconds; an open that takes longer waits for a FIFO's
/// writer, which may never come (on Linux, a FIFO renamed over the path
/// between the check and `SQLite`'s open). duscope then refuses the scan,
/// and the open stays parked on its thread, one of [`PARKED_OPENS`] at
/// most. The deadline is a third of an MCP tool call's 30 seconds, so a
/// call that opens one saved scan is answered with the refusal in time. A
/// call that opens every saved scan (the latest of a path, or every scan
/// `duscope_scans` lists) waits 10 s for each one a FIFO took the place
/// of as it opened, and the calls behind it wait for it to end. At most
/// [`PARKED_OPENS`] such opens wait at once, and past them each open is
/// refused at once until a parked one ends; nothing bounds the total wait,
/// since whoever made a FIFO can end its open by opening it to write, and
/// each race won after that costs a call 10 s again. Past the cap, a
/// lookup of the latest scan of a path (`query/resolve.rs`), `scans`, and
/// the MCP server's tools pass over the scan as unreadable, so they may
/// answer that no saved scan holds the path; only a scan named on the
/// command line answers `index_corrupt`.
pub(crate) const OPEN_DEADLINE: Duration = Duration::from_secs(10);

/// How many times [`connect_held`] has `SQLite` open the descriptor's name
/// while the open fails with `SQLITE_CANTOPEN`: 64, as many as
/// [`duscope_walk::descriptor_path`] asks the name of the system. `SQLite`
/// looks up each element of a name it opens (`appendOnePathElement`) and
/// fails the open on any error but `ENOENT`; macOS fails a lookup of
/// `/dev/fd/N` with `EBADF` for a moment while another process looks up
/// its own descriptor `N`, so that an honest scan failed about one open
/// in 130, `index_corrupt`, while four index benchmarks ran at once (29
/// of about 3,900). The descriptor is open throughout, so the open is
/// tried again; the path, where the platform names no descriptor, is
/// opened once.
pub(super) const NAME_TRIES: u32 = 64;

/// The runs under way that [`Budget`] keeps the steps of, at most: a
/// reader has a few statements open at once.
const RUNS: usize = 64;

/// Entries read at once.
const BLOCK: u32 = 256;

/// Blocks kept, the one used last first.
const BLOCKS: usize = 32;

/// Entries read one at a time and kept, beside the blocks; the whole set is
/// dropped when it fills.
const SINGLES: usize = 16_384;

/// The most bytes of names a block may hold: one holds 260 KiB at most,
/// every name but the root's refused past [`NAME_BYTES`] as it is read. A
/// second line behind that bound: a block past it is refused.
const BLOCK_BYTES: usize = 4 << 20;

/// The most bytes of names the blocks kept hold together: those used least
/// lately are dropped past it. 32 blocks hold 8 MiB at most while names are
/// held to [`NAME_BYTES`]; a second line behind that bound.
const BLOCKS_BYTES: usize = 16 << 20;

/// The most bytes of names the entries read one at a time hold together:
/// the set is dropped past it, as when it fills ([`SINGLES`]), which at
/// [`NAME_BYTES`] a name it reaches no sooner.
const SINGLES_BYTES: usize = 16 << 20;

/// The byte caps of the caches of entries: [`BLOCKS_BYTES`] and
/// [`SINGLES_BYTES`], which a test lowers ([`Opening::caps`]) so that
/// names of 1 KiB meet them before the counts do.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Caps {
    /// The most bytes of names the blocks kept hold together.
    pub(crate) blocks_bytes: usize,
    /// The most bytes of names the entries read one at a time hold.
    pub(crate) singles_bytes: usize,
}

impl Default for Caps {
    fn default() -> Caps {
        Caps {
            blocks_bytes: BLOCKS_BYTES,
            singles_bytes: SINGLES_BYTES,
        }
    }
}

/// Whether the entries read one at a time, `held` of them whose names
/// take `bytes`, keep one more whose name takes `adding`: within
/// [`SINGLES`] entries and `cap` bytes ([`SINGLES_BYTES`]); else the set
/// is dropped before it is kept.
fn singles_keep(held: usize, bytes: usize, adding: usize, cap: usize) -> bool {
    held < SINGLES && bytes.saturating_add(adding) <= cap
}

/// How many of the blocks kept, whose names take `kept` bytes each, the one
/// used last first, stay beside a block just read whose names take `read`:
/// within [`BLOCKS`] blocks in all and `cap` bytes ([`BLOCKS_BYTES`]),
/// those used least lately dropped first.
fn blocks_kept(read: u32, kept: impl IntoIterator<Item = u32>, cap: usize) -> usize {
    let mut total = u64::from(read);
    kept.into_iter()
        .take(BLOCKS - 1)
        .take_while(|&bytes| {
            total = total.saturating_add(u64::from(bytes));
            usize::try_from(total).is_ok_and(|total| total <= cap)
        })
        .count()
}

/// What [`Kept`] counts for a row besides its names and values: no more
/// than the least a row of an index's tables takes in the file.
const ROW_BYTES: u64 = 8;

/// Entries of one block read one at a time before the block is read whole,
/// however far apart: a walk that strides reaches it, scattered reads (a
/// directory's subdirectories, a path's ancestors, the rows a plan returns)
/// seldom do.
const MISSES: u8 = 8;

/// The columns of a directory's node and name, as [`dir_from_row`] reads
/// them.
const DIR_COLUMNS: &str = "id, last_id, files_end, parent_id, depth, cum_apparent, \
     cum_allocated, n_files, n_dirs, mtime, ctime, max_mtime, flags, errors IS NOT NULL, name, \
     atime, btime, mode";

/// The columns of a file's node and name, as [`file_from_row`] reads them,
/// from `files AS f` joined to its parent `dirs AS d`.
const FILE_COLUMNS: &str = "f.id, f.parent_id, f.apparent, f.allocated, f.charged, f.mtime, \
     f.ctime, f.atime, f.btime, f.mode, f.nlink, f.kind, f.flags, d.depth, f.name";

/// [`FILE_COLUMNS`] from `files AS f` alone, `NULL` in place of the
/// parent's depth, which [`Index::read_block`] takes from the block's rows
/// of `dirs`, or looks up.
const BLOCK_FILE_COLUMNS: &str = "f.id, f.parent_id, f.apparent, f.allocated, f.charged, \
     f.mtime, f.ctime, f.atime, f.btime, f.mode, f.nlink, f.kind, f.flags, NULL, f.name";

/// Consecutive entries, from `start`: each one's node and name.
#[derive(Debug)]
struct Block {
    start: u32,
    /// The bytes of its names, at most [`BLOCK_BYTES`]: 4 bytes beside
    /// `start`, so that a block takes 32, as it did before it counted them.
    /// Each read moves the blocks kept, and 40 cost a walk of every entry
    /// of a scan 3% more instructions.
    bytes: u32,
    entries: Vec<(Node, Vec<u8>)>,
}

/// The statements a walk over a saved scan keeps from one read to the next
/// ([`Index::load`]): a block's rows of `dirs` and of `files`, and the
/// depth of a file's parent before the block ([`Index::read_block`]), and
/// an entry's row read alone ([`Index::read_one`]), each prepared at its
/// first use. Each read runs its statement afresh, reset and bound again,
/// so that the step budget ([`Budget`]) holds each run alone, as it holds
/// a statement prepared for one read; the walk prepares each statement
/// once, where a read without them prepares its own.
#[derive(Debug, Default)]
pub(crate) struct Held<'a> {
    dirs: Option<Statement<'a>>,
    files: Option<Statement<'a>>,
    depth: Option<Statement<'a>>,
    dir: Option<Statement<'a>>,
    file: Option<Statement<'a>>,
}

/// The statement of `sql` for one read on `db`: the one `held` keeps,
/// prepared there at its first use; or, for a read that keeps none, one
/// prepared into `fresh` for this read alone.
fn kept<'s, 'a>(
    db: &'a Connection,
    held: Option<&'s mut Option<Statement<'a>>>,
    fresh: &'s mut Option<Statement<'a>>,
    sql: impl FnOnce() -> String,
) -> rusqlite::Result<&'s mut Statement<'a>> {
    Ok(match held.unwrap_or(fresh) {
        Some(stmt) => stmt,
        empty => empty.insert(db.prepare(&sql())?),
    })
}

/// What a scan could not read: a directory's id, the entry's name (none
/// for the directory itself), and the error number.
pub type ScanErrorRow = (u32, Option<Vec<u8>>, i32);

/// A volume the scan met, as its index records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexVolume {
    /// Its device.
    pub dev: u64,
    /// Where it is mounted.
    pub mount_point: Vec<u8>,
    /// The filesystem type.
    pub fs_type: String,
    /// Mounted read-only.
    pub read_only: bool,
    /// Whether the scan entered it.
    pub entered: bool,
    /// Why not; `None` when it did.
    pub reason: Option<String>,
    /// Its size, where recorded.
    pub total_bytes: Option<u64>,
    /// The bytes free on it, where recorded.
    pub free_bytes: Option<u64>,
    /// The bytes its filesystem counts as used, the blocks held back for
    /// root counted free, where recorded.
    pub used_bytes: Option<u64>,
    /// Its mount options.
    pub options: Vec<String>,
    /// How reads move its access times; `None` where the scan did not read
    /// it, a file saved before the format recorded it among them, and a
    /// value this build does not know.
    pub atime_updates: Option<AtimeUpdates>,
}

/// The columns the 3.0 format gained after its first files were written,
/// each by its table: a 3.0 file saved before one has no such column, and
/// the reader takes each of its rows as NULL there. Any other column the
/// writer declares is one a 3.0 file has.
pub(crate) const ADDED_WITHIN_3_0: [(&str, &str); 2] =
    [("scan_volumes", "atime_updates"), ("dirs", "vanished")];

/// A saved scan, open for reading.
#[derive(Debug)]
pub struct Index {
    db: Connection,
    /// The file, as it was checked and opened ([`duscope_walk::open_regular`]):
    /// kept open for as long as the connection, which closes first (fields
    /// drop in order), so that where `SQLite` opened its descriptor's name
    /// (macOS's `/dev/fd/N`) the name is this file's while `SQLite` holds
    /// it, and a second connection to the scan ([`Index::again`]) opens the
    /// same file.
    held: std::fs::File,
    path: PathBuf,
    meta: ScanMeta,
    version: String,
    attrs: Attrs,
    /// `scan_meta.times_absent`: the tree's source left out a modification
    /// time.
    times_absent: bool,
    /// `scan_meta.size_measure`: the one size the tree's source held.
    size_measure: Option<&'static str>,
    len: u32,
    root: PathBuf,
    /// Whether the file has a size index the plans can name.
    sizes_indexed: bool,
    /// The columns of [`ADDED_WITHIN_3_0`] the file lacks, saved before
    /// the format added them.
    absent: Vec<(&'static str, &'static str)>,
    /// Whether the file has a `dirs_parent_name` a search reads
    /// ([`has_parent_index`]); without one, a directory's subdirectories
    /// are read from sibling to sibling.
    parents_indexed: bool,
    /// The blocks read last, the latest first.
    blocks: RefCell<Vec<Block>>,
    /// Entries read one at a time, until their block has been missed
    /// [`MISSES`] times.
    singles: RefCell<HashMap<u32, (Node, Vec<u8>)>>,
    /// The bytes of the names of the entries read one at a time.
    singles_bytes: std::cell::Cell<usize>,
    /// The caches' byte caps.
    caps: Caps,
    /// Each block's entries read one at a time, by the block's first id.
    misses: RefCell<HashMap<u32, u8>>,
    /// The entry read alone last: the next one beside it is a walk.
    last_miss: std::cell::Cell<Option<u32>>,
    /// The first read that failed after the file opened.
    failed: RefCell<Option<String>>,
    /// The directories whose subtrees' rows have been held to the layout
    /// ([`Index::hold_subtree`]).
    held_subtrees: RefCell<Vec<u32>>,
    /// The steps each statement may take.
    budget: Arc<Budget>,
    /// How a second connection to the scan is opened ([`Index::again`],
    /// [`Index::connect_again`]): as this one was.
    reopen: Reopen,
}

impl Index {
    /// Opens the index at `path` read-only. A file that is not an index,
    /// is damaged, or has a schema no duscope writes is
    /// [`CoreError::IndexCorrupt`]; one of another major version
    /// [`CoreError::IndexVersion`].
    pub fn open(path: &Path) -> Result<Index, CoreError> {
        Index::open_on(path, None)
    }

    /// [`Index::open`], the file's blocks on disk and the data it holds
    /// read from `disk` where given, a test's figures, and from the file
    /// itself otherwise.
    pub(crate) fn open_on(path: &Path, disk: Option<&dyn OnDisk>) -> Result<Index, CoreError> {
        Index::opened(path, disk, &Opening::default())
    }

    /// A second reader of the same scan, from the same open file: `SQLite`
    /// opens its descriptor's name where the platform has one, and its path
    /// otherwise, under the deadline ([`connect_held`]), and the connection
    /// is checked as the first one was ([`Index::from_held`]).
    pub(crate) fn again(&self) -> Result<Index, CoreError> {
        let held = self.held.try_clone().map_err(|e| self.not_again(&e))?;
        Index::from_held(&self.path, held, None, &self.reopen.opening())
    }

    /// The system's refusal `e` of a second descriptor of the file (the
    /// descriptor limit met): [`CoreError::IndexUnreadable`], as the file
    /// holds nothing that decides it.
    fn not_again(&self, e: &std::io::Error) -> CoreError {
        let file = self.path.display().to_string();
        Unopened::opened(e, format!("it could not be opened again: {e}")).error(&file, |message| {
            CoreError::IndexCorrupt {
                file: file.clone(),
                message,
                budget_cut: false,
            }
        })
    }

    /// A connection of its own to the same file, the sandbox of `query
    /// --sql`, which sets its own limits on it: opened as the open opens
    /// its own ([`connect_held`]), and checked as the open checks its own
    /// before any other statement runs on it: the schema
    /// ([`check_schema`]), the layout ([`held_to_layout`]) and the page
    /// size ([`page_size`]). Every connection to a saved scan is checked
    /// so before its first statement, this one included: an immutable
    /// connection loads its schema once and never again, so the schema
    /// checked is the one every later statement on it reads, whatever is
    /// written to the file or put at its path after. Where the platform
    /// names no descriptor, the path is opened again, and what is there
    /// now is what is checked.
    ///
    /// `temp_store` is set first: once a connection's temporary database is
    /// open, setting it resets every schema of the connection, which the
    /// next statement would load again unchecked. Set before the check,
    /// nothing after it changes the schema the connection reads.
    pub(crate) fn connect_again(&self) -> Result<Connection, CoreError> {
        let corrupt = |message: String| CoreError::IndexCorrupt {
            file: self.path.display().to_string(),
            message,
            budget_cut: false,
        };
        let file = self.path.display().to_string();
        let held = self.held.try_clone().map_err(|e| self.not_again(&e))?;
        let (mut db, _) = connect_file(&self.path, held, &self.reopen.opening())
            .map_err(|e| e.error(&file, corrupt))?;
        db.execute_batch("PRAGMA temp_store = MEMORY;")
            .map_err(|e| corrupt(read_error(&e)))?;
        let tables = schema_of(&mut db, &Arc::default()).map_err(|e| e.error(&file, corrupt))?;
        held_to_layout(&tables).map_err(corrupt)?;
        page_size(&db).map_err(|e| corrupt(read_error(&e)))?;
        Ok(db)
    }

    /// [`Index::open_on`], opened as `opening` says.
    pub(crate) fn opened(
        path: &Path,
        disk: Option<&dyn OnDisk>,
        opening: &Opening,
    ) -> Result<Index, CoreError> {
        // The one open of the scan's path duscope makes: a FIFO, a device or
        // a symbolic link there is refused at once, unopened, and nothing
        // waits.
        // The system's refusal (its permissions, the descriptor limit, a
        // failing disk) is the system's, said so, never the file's content.
        let held = duscope_walk::open_regular(path).map_err(|e| {
            let file = path.display().to_string();
            let mut refused = Unopened::opened(&e, format!("it could not be opened: {e}"));
            if refused.system.is_none() {
                refused.message = format!("it is not a saved scan's file: {e}");
            }
            refused.error(&file, |message| CoreError::IndexCorrupt {
                file: file.clone(),
                message,
                budget_cut: false,
            })
        })?;
        Index::from_held(path, held, disk, opening)
    }

    /// The scan at `path`, `held` its file as it was checked and opened.
    fn from_held(
        path: &Path,
        held: std::fs::File,
        disk: Option<&dyn OnDisk>,
        opening: &Opening,
    ) -> Result<Index, CoreError> {
        let file = path.display().to_string();
        let budget = Arc::new(Budget::default());
        let corrupt = |message: String| CoreError::IndexCorrupt {
            file: file.clone(),
            message: budget.explain(message),
            budget_cut: budget.cut(),
        };
        if let Some(before) = &opening.before {
            before();
        }
        let (mut db, held) =
            connect_file(path, held, opening).map_err(|e| e.error(&file, corrupt))?;
        if let Some(after) = &opening.after {
            after();
        }
        let tables = schema_of(&mut db, &Arc::default()).map_err(|e| e.error(&file, corrupt))?;
        Budget::install(&budget, &mut db, disk.unwrap_or(&held))
            .map_err(|e| corrupt(read_error(&e)))?;
        // The version first: a file of another major may lay out its tables
        // differently. Every table is held to the layout after it, before a
        // row of it is read.
        let version = index_version(&db, &tables).map_err(corrupt)?;
        if major(&version) != Some(MAJOR) {
            return Err(CoreError::IndexVersion {
                file,
                found: version,
            });
        }
        held_to_layout(&tables).map_err(corrupt)?;
        let keys = meta_keys(&db).map_err(corrupt)?;
        let meta = Meta(&keys);
        let tool = meta.text("tool_version");
        if !is_version(&tool) {
            return Err(corrupt(format!(
                "scan_meta.tool_version {tool:?} is not a duscope version"
            )));
        }
        let id = meta.text("scan_id");
        let scan_id = ScanId::parse(&id)
            .ok_or_else(|| corrupt(format!("scan_meta.scan_id {id:?} is not a scan id")))?;
        let attrs = match meta.text("attrs").as_str() {
            "full" => Attrs::Full,
            _ => Attrs::Basic,
        };
        let len = entry_count(&db, meta.int("n_entries")).map_err(corrupt)?;
        let root_bytes = held_root(meta.bytes("root")).map_err(corrupt)?;
        let read = ScanMeta {
            scan_id,
            root: root_bytes.clone(),
            root_as_given: meta.bytes("root_as_given"),
            started_at: meta.int("started_at"),
            finished_at: meta.int("finished_at"),
            options: meta.text("options"),
            platform: meta.text("platform"),
            scanning_uid: u32::try_from(meta.int("scanning_uid")).unwrap_or(0),
            thread_count: unsigned(meta.int("thread_count")),
            size_kind: if meta.text("size_kind") == "apparent" {
                "apparent"
            } else {
                "allocated"
            },
            volume_total: unsigned(meta.int("volume_total")),
            volume_free: unsigned(meta.int("volume_free")),
            unaccounted_bytes: meta.opt_int("unaccounted_bytes").map(unsigned),
            error_count: unsigned(meta.int("error_count")),
            vanished_count: unsigned(meta.int("vanished_count")),
            excluded_count: unsigned(meta.int("excluded_count")),
            clones_unavailable: meta.int("clones_unavailable") != 0,
            incremental: meta.int("incremental") != 0,
            parent_scan_id: meta.opt_text("parent_scan_id"),
            source: meta.text("source"),
            tool_version: meta.text("tool_version"),
        };
        Ok(Index {
            sizes_indexed: has_size_index(&db).map_err(|e| corrupt(read_error(&e)))?,
            absent: absent_columns(&tables),
            parents_indexed: has_parent_index(&db).map_err(|e| corrupt(read_error(&e)))?,
            db,
            held,
            path: path.to_owned(),
            root: PathBuf::from(OsStr::from_bytes(&root_bytes)),
            meta: read,
            version,
            attrs,
            // A file written before the two facts holds neither key:
            // nothing left out, both sizes held.
            times_absent: meta.opt_int("times_absent").is_some_and(|n| n != 0),
            size_measure: meta.size_measure(),
            len,
            blocks: RefCell::new(Vec::new()),
            singles: RefCell::new(HashMap::new()),
            singles_bytes: std::cell::Cell::new(0),
            caps: opening.caps,
            misses: RefCell::new(HashMap::new()),
            last_miss: std::cell::Cell::new(None),
            failed: RefCell::new(None),
            held_subtrees: RefCell::new(Vec::new()),
            budget,
            reopen: Reopen {
                deadline: opening.deadline,
                by_name: opening.by_name,
                name: opening.name,
                parked: opening.parked,
            },
        })
    }

    /// What `scan_meta` records.
    pub fn meta(&self) -> &ScanMeta {
        &self.meta
    }

    /// The index file's path.
    pub fn file(&self) -> &Path {
        &self.path
    }

    /// The rows of `table`, one of the layout's; `None` when the file has
    /// no such table (an index of another minor). `dirs` and `files` are
    /// the root's counts, which walking either table would only repeat.
    pub fn rows(&self, table: &str) -> Result<Option<u64>, CoreError> {
        let corrupt = |e: rusqlite::Error| self.corrupt(&e);
        let present: bool = self
            .db
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .map_err(corrupt)?;
        if !present {
            return Ok(None);
        }
        match table {
            "dirs" => return Ok(Some(self.node(0).dir_count)),
            "files" => return Ok(Some(self.node(0).file_count)),
            _ => {}
        }
        // The name comes from the built-in layout, never from a user.
        // `count(1)`, not `count(*)`: SQLite counts a whole table for
        // `count(*)` in one step, which no step budget stops, and a file
        // whose pages lead back to one another never ends it.
        let count: i64 = self
            .db
            .query_row(&format!("SELECT count(1) FROM \"{table}\""), [], |row| {
                row.get(0)
            })
            .map_err(corrupt)?;
        Ok(Some(unsigned(count)))
    }

    /// The connection, for the query plans.
    pub(crate) fn db(&self) -> &Connection {
        &self.db
    }

    /// A count of what a read that keeps every row it reads of `table`
    /// holds, which fails the read once it passes the bytes the file holds.
    pub(crate) fn kept(&self, table: &'static str) -> Kept {
        Kept {
            table,
            held: self.budget.bytes.load(Ordering::Relaxed),
            taken: 0,
        }
    }

    /// Whether the file has a size index the queries can name with
    /// `INDEXED BY files_allocated`, which fails on a file without one: an
    /// index of that name on `files`, over the whole table, whose first key
    /// is `allocated`, in either direction, and not unique. Without one,
    /// the queries that would walk it read the tables instead.
    pub(crate) fn size_index(&self) -> bool {
        self.sizes_indexed
    }

    /// Whether the file has `table.column`: not where it is one of the
    /// columns added within 3.0 ([`ADDED_WITHIN_3_0`]) and the file, saved
    /// by a build of `main` before it, lacks it. A read that names such a
    /// column reads it only where the file has it.
    pub(crate) fn holds_added(&self, table: &str, column: &str) -> bool {
        !self.absent.contains(&(table, column))
    }

    /// The index version the file records.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The attributes the scan collected.
    pub fn attrs(&self) -> Attrs {
        self.attrs
    }

    /// Whether the tree is an import of another tool's file
    /// (`scan_meta.source` `import:<format>`), which holds what the file
    /// held: never a change time, an access or creation time.
    pub fn imported(&self) -> bool {
        self.meta.source.starts_with("import:")
    }

    /// Whether the tree's source left out the modification time of an
    /// entry, which then reads as 0 (`scan_meta.times_absent`): an import
    /// of ncdu's export made without `-e`, or of a `.gpscan` whose elements
    /// lack `modified`. Every age question refuses such a scan.
    pub fn times_absent(&self) -> bool {
        self.times_absent
    }

    /// Whether the scan records each entry's change time: a scan does, an
    /// import never does, as no format it reads holds one.
    pub fn holds_ctimes(&self) -> bool {
        !self.imported()
    }

    /// The one size the tree's source held, `apparent` or `allocated`,
    /// which both of an entry's sizes hold (`scan_meta.size_measure`): a
    /// `.gpscan`'s, in the measure it names; `None` where both are held.
    pub fn size_measure(&self) -> Option<&'static str> {
        self.size_measure
    }

    /// Whether the scan holds each entry's owner and mode: a scan with
    /// `--attrs full` does, and an import whose file gave them (ncdu's
    /// `-e`), its root's mode read.
    pub fn holds_modes(&self) -> bool {
        self.attrs == Attrs::Full || (self.imported() && self.node(0).mode.is_some())
    }

    /// The first read that failed after the file opened, which the queries
    /// read as an empty entry.
    pub fn failure(&self) -> Option<String> {
        self.failed.borrow().clone()
    }

    /// Whether a read has failed since the file opened ([`Index::failure`]):
    /// from then on every entry reads as empty without a query, since the
    /// verb fails `index_corrupt` whatever else it reads, and a walk over
    /// the ids stops ([`crate::query::ids`]).
    pub fn failed(&self) -> bool {
        self.failed.borrow().is_some()
    }

    /// Every volume the scan met, in the order it met them, holding no more
    /// than the file does (`Kept`), read under the longer limit
    /// (`long_values`).
    pub fn volumes(&self) -> Vec<IndexVolume> {
        let read = || -> rusqlite::Result<Vec<IndexVolume>> {
            let mut kept = self.kept("scan_volumes");
            let mut stmt = self.db.prepare(&format!(
                "SELECT mount_point, fs_type, read_only, entered, reason, total_bytes, \
                 free_bytes, options, dev, used_bytes, {} FROM scan_volumes ORDER BY rowid",
                self.column_or_null("scan_volumes", "atime_updates")
            ))?;
            let rows = stmt.query_map([], |row| {
                let mount_point: Vec<u8> = row.get(0)?;
                let fs_type: String = row.get(1)?;
                let reason: Option<String> = row.get(4)?;
                let options: Option<String> = row.get(7)?;
                let atime_updates: Option<String> = row.get(10)?;
                kept.row(
                    mount_point.len()
                        + fs_type.len()
                        + reason.as_ref().map_or(0, String::len)
                        + options.as_ref().map_or(0, String::len)
                        + atime_updates.as_ref().map_or(0, String::len),
                )?;
                Ok(IndexVolume {
                    dev: unsigned(row.get(8)?),
                    mount_point,
                    fs_type,
                    read_only: row.get(2)?,
                    entered: row.get(3)?,
                    reason,
                    total_bytes: row.get::<_, Option<i64>>(5)?.map(unsigned),
                    free_bytes: row.get::<_, Option<i64>>(6)?.map(unsigned),
                    used_bytes: row.get::<_, Option<i64>>(9)?.map(unsigned),
                    options: options
                        .filter(|o| !o.is_empty())
                        .map(|o| o.split(',').map(str::to_owned).collect())
                        .unwrap_or_default(),
                    atime_updates: atime_updates.as_deref().and_then(AtimeUpdates::named),
                })
            })?;
            rows.collect()
        };
        long_values(&self.db, read).unwrap_or_else(|e| {
            self.fail(&e);
            Vec::new()
        })
    }

    /// `column` of `table`, to name in a statement's result: `NULL` where
    /// the file was saved before the format added it ([`ADDED_WITHIN_3_0`]).
    pub(crate) fn column_or_null(&self, table: &str, column: &'static str) -> &'static str {
        if self.absent.contains(&(table, column)) {
            "NULL"
        } else {
            column
        }
    }

    /// The directories the excludes kept the scan out of: each one's id and
    /// why (`excluded`, `excluded_cache` or `skipped_containers`), in id
    /// order.
    pub fn excluded(&self) -> Vec<(u32, &'static str)> {
        if self.meta.excluded_count == 0 {
            return Vec::new();
        }
        let read = || -> rusqlite::Result<Vec<(u32, &'static str)>> {
            // The mask as the partial index `dirs_excluded` spells it, so
            // the database reads that index rather than every row.
            const _: () = assert!(EXCLUDED | EXCLUDED_CACHE == 3072);
            let mut kept = self.kept("dirs");
            let mut stmt = self
                .db
                .prepare("SELECT id, flags FROM dirs WHERE flags & 3072 != 0 ORDER BY id")?;
            let rows = stmt.query_map([], |row| {
                kept.row(0)?;
                let flags: u32 = row.get(1)?;
                let reason = if flags & SKIPPED_CONTAINERS != 0 {
                    "skipped_containers"
                } else if flags & EXCLUDED_CACHE != 0 {
                    "excluded_cache"
                } else {
                    "excluded"
                };
                Ok((row.get(0)?, reason))
            })?;
            rows.collect()
        };
        read().unwrap_or_else(|e| {
            self.fail(&e);
            Vec::new()
        })
    }

    /// The directories with ids from `first` to `last` that could not be
    /// read: the whole scan's, or a subtree's.
    pub fn unreadable_dirs(&self, first: u32, last: u32) -> u64 {
        if self.meta.error_count == 0 {
            return 0;
        }
        self.db
            .query_row(
                "SELECT COUNT(*) FROM dirs WHERE errors IS NOT NULL AND id BETWEEN ?1 AND ?2",
                [first, last],
                |row| row.get::<_, i64>(0),
            )
            .map_or_else(
                |e| {
                    self.fail(&e);
                    0
                },
                unsigned,
            )
    }

    /// The entries that vanished in the directories with ids from `first`
    /// to `last` (`dirs.vanished`): those they listed that were gone before
    /// the scan read them, and each directory that was itself gone, the
    /// whole scan's or a subtree's. A range that holds no directory, a
    /// file's, holds none that vanished: 0. `None` where the file keeps no
    /// folder's count in the range: a 3.0 file saved by a build of `main`
    /// before the column, or one that holds NULL throughout the range; the
    /// scan's own `vanished_count` is then all there is. A scan that counted
    /// none (`vanished_count` 0, as every import's is) answers 0 unread.
    pub fn vanished_under(&self, first: u32, last: u32) -> Option<u64> {
        if !self.holds_added("dirs", "vanished") {
            return None;
        }
        if self.meta.vanished_count == 0 {
            return Some(0);
        }
        self.db
            .query_row(
                "SELECT count(*), count(vanished), sum(vanished) FROM dirs \
                 WHERE id BETWEEN ?1 AND ?2",
                [first, last],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                },
            )
            .map_or_else(
                |e| {
                    self.fail(&e);
                    None
                },
                |(dirs, counted, sum)| {
                    (dirs == 0 || counted > 0).then(|| unsigned(sum.unwrap_or(0)))
                },
            )
    }

    /// The directories with ids from `first` to `last` that could not be
    /// read, and the entries they listed but could not examine.
    pub fn errors_under(&self, first: u32, last: u32) -> u64 {
        if self.meta.error_count == 0 {
            return 0;
        }
        let entries = self
            .db
            .query_row(
                "SELECT COUNT(*) FROM scan_errors WHERE dir_id BETWEEN ?1 AND ?2",
                [first, last],
                |row| row.get::<_, i64>(0),
            )
            .map_or_else(
                |e| {
                    self.fail(&e);
                    0
                },
                unsigned,
            );
        self.unreadable_dirs(first, last) + entries
    }

    /// What the scan could not read: each unreadable directory (its id, no
    /// name, and the error number), and each entry a directory listed but
    /// could not examine (the directory's id, the entry's name, the error
    /// number), each such directory a row of `dirs`.
    /// Together they hold no more than the file does (`Kept`), each name no
    /// more than `NAME_BYTES`.
    pub fn scan_errors(&self) -> Result<Vec<ScanErrorRow>, CoreError> {
        let read = || -> rusqlite::Result<Vec<ScanErrorRow>> {
            let mut kept = self.kept("dirs and scan_errors");
            let mut out: Vec<ScanErrorRow> = self
                .db
                .prepare("SELECT id, errors FROM dirs WHERE errors IS NOT NULL")?
                .query_map([], |row| {
                    kept.row(0)?;
                    Ok((row.get(0)?, None, row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut stmt = self.db.prepare(
                "SELECT e.dir_id, e.name, e.errno, d.id IS NOT NULL FROM scan_errors AS e \
                 LEFT JOIN dirs AS d ON d.id = e.dir_id",
            )?;
            let entries = stmt.query_map([], |row| {
                let dir: u32 = row.get(0)?;
                error_dir(dir, row.get(3)?)?;
                let name = error_name(dir, row.get(1)?)?;
                kept.row(name.len())?;
                Ok((dir, Some(name), row.get(2)?))
            })?;
            for entry in entries {
                out.push(entry?);
            }
            Ok(out)
        };
        read().map_err(|e| self.corrupt(&e))
    }

    /// `PRAGMA quick_check`: empty when the file is sound, else each
    /// problem it found.
    pub fn quick_check(&self) -> Result<Vec<String>, CoreError> {
        let mut stmt = self
            .db
            .prepare("PRAGMA quick_check")
            .map_err(|e| self.corrupt(&e))?;
        let rows: rusqlite::Result<Vec<String>> = stmt
            .query_map([], |row| row.get(0))
            .map_err(|e| self.corrupt(&e))?
            .collect();
        let rows = rows.map_err(|e| self.corrupt(&e))?;
        Ok(rows.into_iter().filter(|r| r != "ok").collect())
    }

    /// The entry at `rel`, a path below the root given as its components;
    /// `None` when the scan holds no such entry. A component matches byte
    /// for byte, or, failing that, as its volume compares names: without
    /// case where the volume is case-insensitive, in NFC where it treats a
    /// name's composed and decomposed forms as one. Subdirectories are found
    /// through `dirs_parent_name` where the file has it, and otherwise among
    /// the directory's subdirectories, read from sibling to sibling; files in
    /// their directory's id range. A directory `dirs_parent_name` finds is
    /// taken only from its own row (`Index::indexed_subdir`): the index's
    /// entry gives the name and parent it was found by, and a file's entry
    /// can point at another row. A component longer than any name
    /// (`NAME_BYTES`) names no entry.
    pub fn lookup<'a>(&self, rel: impl IntoIterator<Item = &'a [u8]>) -> Option<u32> {
        self.search(rel).ok()
    }

    /// [`Index::lookup`], and where it ended when it found nothing: the
    /// directory that lists no such entry, and how many components of `rel`
    /// lead to it. `None` where a read failed, or where no row is missing:
    /// the scan holds an entry on the way that is no directory, or a
    /// component is longer than any name.
    pub(crate) fn search<'a>(
        &self,
        rel: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<u32, Option<(u32, usize)>> {
        let found = (|| -> rusqlite::Result<Result<u32, Option<(u32, usize)>>> {
            let mut dirs = if self.parents_indexed {
                Some(self.db.prepare(
                    "SELECT id FROM dirs INDEXED BY dirs_parent_name \
                     WHERE parent_id = ?1 AND name = ?2",
                )?)
            } else {
                None
            };
            let mut files = self
                .db
                .prepare("SELECT id FROM files WHERE id BETWEEN ?1 AND ?2 AND name = ?3")?;
            let root = self.node(0);
            // The entry reached, and the end of its own files when it is a
            // directory.
            let (mut at, mut files_end) = (0u32, root.is_dir().then_some(root.files_end));
            for (n, name) in rel.into_iter().enumerate() {
                let Some(end) = files_end else {
                    return Ok(Err(None));
                };
                if name.len() > NAME_BYTES {
                    return Ok(Err(None));
                }
                let dir = if let Some(dirs) = dirs.as_mut() {
                    let dir = dirs
                        .query_row(rusqlite::params![at, name], |row| row.get(0))
                        .optional()?
                        .and_then(|id| self.indexed_subdir(at, id, |candidate| candidate == name));
                    if self.failed() {
                        return Ok(Err(None));
                    }
                    dir
                } else {
                    let dir = self.subdir_where(at, |candidate| candidate == name);
                    if self.failed() {
                        return Ok(Err(None));
                    }
                    dir
                };
                let exact = match dir {
                    Some(dir) => Some(dir),
                    None => files
                        .query_row(rusqlite::params![at + 1, end, name], |row| {
                            Ok((row.get(0)?, None))
                        })
                        .optional()?,
                };
                let found = match exact {
                    Some(found) => Some(found),
                    None => self.folded(at, end, name)?,
                };
                let Some(found) = found else {
                    return Ok(Err(Some((at, n)).filter(|_| !self.failed())));
                };
                (at, files_end) = found;
            }
            Ok(Ok(at))
        })();
        found.unwrap_or_else(|e| {
            self.fail(&e);
            Err(None)
        })
    }

    /// Holds the entries of directory `dir` that could hide one from a
    /// lookup to what `dir`'s own row says of them: its subdirectories where
    /// `dirs`, else its own files. For `clean` alone, which takes an entry
    /// the scan has no row for as made since. Each id from the directory's
    /// first to its last has its row there, which names `dir` its parent and
    /// a name a directory can list, and `dirs_parent_name` has each
    /// subdirectory by its name, and no other. The first that does not is
    /// the scan's failed read. What no read can tell is a name changed into
    /// another a directory can list: a file's, or a subdirectory's in its
    /// row and its entry alike.
    ///
    /// Each row is read by itself and none is kept, so a directory of any
    /// number of entries takes no memory; once `stop` is set the read ends.
    pub(crate) fn hold_entries(&self, dir: u32, dirs: bool, stop: &AtomicBool) {
        if self.failed() {
            return;
        }
        let node = self.node(dir);
        if self.failed() || !node.is_dir() {
            return;
        }
        let held = if dirs {
            self.hold_subdirs(&node, stop)
        } else {
            self.hold_files(&node, stop)
        };
        if let Err(e) = held {
            self.fail(&e);
        }
    }

    /// [`Index::hold_entries`], of the own files of directory `dir`, and the
    /// entry after them, where its files would go on were its `files_end`
    /// too low.
    fn hold_files(&self, dir: &Node, stop: &AtomicBool) -> rusqlite::Result<()> {
        let mut stmt = self.db.prepare(
            "SELECT id, parent_id, name FROM files WHERE id > ?1 AND id <= ?2 ORDER BY id",
        )?;
        let mut rows = stmt.query([dir.id, dir.files_end])?;
        let mut last = dir.id;
        while let Some(row) = rows.next()? {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let (id, parent): (u32, u32) = (row.get(0)?, row.get(1)?);
            if id.checked_sub(1) != Some(last) || parent != dir.id {
                break;
            }
            name_fits("files", id, row.get_ref(2)?.as_blob()?)?;
            last = id;
        }
        if last != dir.files_end {
            let what = format!(
                "its files_end takes in id {} as a file, which is not a file whose parent_id is \
                 {}",
                last.saturating_add(1),
                dir.id
            );
            return Err(misplaced("dirs", dir.id, &what));
        }
        if dir.files_end < dir.last_id {
            crate::query::own_child(self, dir.id, dir.files_end.saturating_add(1), true);
        }
        Ok(())
    }

    /// [`Index::hold_entries`], of the subdirectories of directory `dir`,
    /// from each to the one after its subtree. Nothing where the file has no
    /// `dirs_parent_name` a search reads: the lookup then read them so
    /// itself ([`Index::subdirs_in`]).
    fn hold_subdirs(&self, dir: &Node, stop: &AtomicBool) -> rusqlite::Result<()> {
        if !self.parents_indexed {
            return Ok(());
        }
        let mut stmt = self.db.prepare(
            "SELECT d.parent_id, d.last_id, d.name, EXISTS (SELECT 1 FROM dirs AS i \
             INDEXED BY dirs_parent_name WHERE i.parent_id = ?1 AND i.name = d.name \
             AND i.id = ?2) FROM dirs AS d WHERE d.id = ?2",
        )?;
        let (mut last, mut count) = (dir.files_end, 0u64);
        while last < dir.last_id {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let id = last.saturating_add(1);
            let row = stmt
                .query_row([dir.id, id], |row| {
                    let parent: Option<u32> = row.get(0)?;
                    name_fits("dirs", id, row.get_ref(2)?.as_blob()?)?;
                    Ok((
                        parent == Some(dir.id),
                        row.get::<_, u32>(1)?,
                        row.get::<_, bool>(3)?,
                    ))
                })
                .optional()?;
            let Some((true, end, listed)) = row else {
                let what = format!(
                    "its last_id takes in id {id} as a directory, which is not a directory whose \
                     parent_id is {}",
                    dir.id
                );
                return Err(misplaced("dirs", dir.id, &what));
            };
            if !(id..=dir.last_id).contains(&end) {
                crate::query::unfilled(self, dir.id, dir.files_end, dir.last_id);
                return Ok(());
            }
            if !listed {
                return Err(misplaced("dirs", id, "dirs_parent_name does not list it"));
            }
            (last, count) = (end, count + 1);
        }
        // Every entry of the folder's, one of a lower id too: the lookup
        // takes the first of a name, and drops it where its row lies
        // elsewhere.
        let listed: i64 = self.db.query_row(
            "SELECT count(*) FROM dirs INDEXED BY dirs_parent_name WHERE parent_id = ?1",
            [dir.id],
            |row| row.get(0),
        )?;
        if unsigned(listed) != count {
            let what =
                format!("dirs_parent_name lists {listed} directories in it, and it holds {count}");
            return Err(misplaced("dirs", dir.id, &what));
        }
        Ok(())
    }

    /// The entry in directory `at` (its own files up to `files_end`) whose
    /// name is `name` as the directory's volume compares names; `None` on a
    /// volume that compares bytes, or when none matches.
    fn folded(
        &self,
        at: u32,
        files_end: u32,
        name: &[u8],
    ) -> rusqlite::Result<Option<(u32, Option<u32>)>> {
        let Some(fold) = self.fold_of(at)? else {
            return Ok(None);
        };
        let want = fold.apply(name);
        if self.parents_indexed {
            let mut dirs = self.db.prepare(
                "SELECT id FROM dirs INDEXED BY dirs_parent_name WHERE parent_id = ?1 ORDER BY id",
            )?;
            let mut rows = dirs.query([at])?;
            while let Some(row) = rows.next()? {
                let found =
                    self.indexed_subdir(at, row.get(0)?, |candidate| fold.apply(candidate) == want);
                if self.failed() {
                    return Ok(None);
                }
                if found.is_some() {
                    return Ok(found);
                }
            }
        } else if let Some(dir) = self.subdir_where(at, |candidate| fold.apply(candidate) == want) {
            return Ok(Some(dir));
        }
        let mut files = self
            .db
            .prepare("SELECT id, name FROM files WHERE id BETWEEN ?1 AND ?2 ORDER BY id")?;
        let mut rows = files.query([at + 1, files_end])?;
        while let Some(row) = rows.next()? {
            let id: u32 = row.get(0)?;
            let candidate = name_of("files", id, row.get(1)?)?;
            if fold.apply(&candidate) == want {
                return Ok(Some((id, None)));
            }
        }
        Ok(None)
    }

    /// The directory `id`, which `dirs_parent_name` gave as a subdirectory of
    /// directory `at`, when its own row says so and its name `matches`: its
    /// id and the end of its own files, both from that row. The index's
    /// entry holds a name and a parent of its own, which need not be the
    /// row's: the row must be a directory whose parent is `at` and whose id
    /// lies in `at`'s subtree, or the entry finds nothing.
    fn indexed_subdir(
        &self,
        at: u32,
        id: u32,
        matches: impl Fn(&[u8]) -> bool,
    ) -> Option<(u32, Option<u32>)> {
        let node = self.node(id);
        let inside = at < id && id <= self.node(at).last_id;
        (node.is_dir() && node.parent == at && inside && matches(&self.name(id)))
            .then_some((id, Some(node.files_end)))
    }

    /// The first subdirectory of directory `at`, read from sibling to
    /// sibling ([`TreeView::child_dirs`]), whose name `matches`: its id and
    /// the end of its own files. For a file without `dirs_parent_name`.
    fn subdir_where(&self, at: u32, matches: impl Fn(&[u8]) -> bool) -> Option<(u32, Option<u32>)> {
        self.child_dirs(at)
            .into_iter()
            .find(|&(id, _)| matches(&self.name(id)))
            .map(|(id, _)| (id, Some(self.node(id).files_end)))
    }

    /// How the volume directory `dir` is on compares names; `None` where it
    /// compares bytes.
    fn fold_of(&self, dir: u32) -> rusqlite::Result<Option<Fold>> {
        let volume: Option<(Option<bool>, String)> = self
            .db
            .query_row(
                "SELECT v.case_sensitive, v.normalization FROM dirs AS d \
                 JOIN scan_volumes AS v ON v.dev = d.dev WHERE d.id = ?1 LIMIT 1",
                [dir],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(volume.and_then(|(case_sensitive, normalization)| {
            let fold = Fold {
                case: case_sensitive == Some(false),
                nfc: normalization == "insensitive",
            };
            (fold.case || fold.nfc).then_some(fold)
        }))
    }

    /// `path`, absolute, as components below the scan's root: matched byte
    /// for byte, or as the root's volume compares names, so a root typed in
    /// another case still holds the path. `None` when the root does not
    /// contain it.
    pub fn below_root<'p>(&self, path: &'p Path) -> Option<Vec<&'p [u8]>> {
        let names = |rest: &mut dyn Iterator<Item = Component<'p>>| -> Option<Vec<&'p [u8]>> {
            let mut out = Vec::new();
            for component in rest {
                match component {
                    Component::Normal(name) => out.push(name.as_bytes()),
                    Component::CurDir => {}
                    _ => return None,
                }
            }
            Some(out)
        };
        if let Ok(rel) = path.strip_prefix(&self.root) {
            return names(&mut rel.components());
        }
        let fold = match self.fold_of(0) {
            Ok(fold) => fold?,
            Err(e) => {
                self.fail(&e);
                return None;
            }
        };
        let mut asked = path.components();
        for root in self.root.components() {
            let given = asked.next()?;
            let same = root == given
                || fold.apply(root.as_os_str().as_bytes())
                    == fold.apply(given.as_os_str().as_bytes());
            if !same {
                return None;
            }
        }
        names(&mut asked)
    }

    /// Whether the scan read the entry `id`: not a directory it listed but
    /// kept out of (an exclude, a cache rule), could not read, or a mount
    /// point or automount point it did not enter. One its flags say the scan
    /// kept out of holds no rows (`unentered_ids`).
    pub fn entered(&self, id: u32) -> bool {
        let skipped = self
            .db
            .query_row(
                "SELECT flags, files_end, last_id, errors FROM dirs WHERE id = ?1",
                [id],
                |row| {
                    let flags: u32 = row.get(0)?;
                    unentered_ids(id, flags, row.get(1)?, row.get(2)?)?;
                    let unread = unread(id, row.get(3)?)?;
                    Ok(unread || flags & UNENTERED != 0)
                },
            )
            .optional();
        match skipped {
            Ok(Some(true)) => return false,
            Ok(_) => {}
            Err(e) => {
                self.fail(&e);
                return false;
            }
        }
        // Its absolute path, which a mount point is spelt as.
        let path = abs_path(self, id);
        !self
            .volumes()
            .iter()
            .any(|v| !v.entered && v.mount_point == path)
    }

    /// The first link of the inode entry `id` is a link of, where the scan
    /// met more than one (`shared_members.link_first`): the link its bytes
    /// are charged to, `id` itself when it is that link. `None` for an
    /// entry no other link shares.
    pub fn first_link(&self, id: u32) -> Option<u32> {
        let first = self
            .db
            .query_row(
                "SELECT link_first FROM shared_members WHERE id = ?1",
                [id],
                |row| row.get::<_, Option<u32>>(0),
            )
            .optional();
        match first {
            Ok(first) => first.flatten(),
            Err(e) => {
                self.fail(&e);
                None
            }
        }
    }

    /// The device directory `id` lies on (`dirs.dev`): the volume the walk
    /// read it on, by whatever path it reached it (macOS's Data volume holds
    /// `/Users` through a firmlink, outside its mount point). One row, where
    /// [`TreeView::volume_roots`] reads every directory under `id`. `None`
    /// for an id no directory has.
    pub fn dir_dev(&self, id: u32) -> Option<u64> {
        let dev = self
            .db
            .query_row("SELECT dev FROM dirs WHERE id = ?1", [id], |row| {
                row.get::<_, i64>(0)
            })
            .optional();
        match dev {
            Ok(dev) => dev.map(unsigned),
            Err(e) => {
                self.fail(&e);
                None
            }
        }
    }

    /// Keeps a failed query's error as the first failed read, when it is:
    /// an [`CoreError::IndexCorrupt`]'s message alone, as [`Index::fail`]
    /// keeps a read's, since each verb names the file when it reports it.
    pub(crate) fn record(&self, e: &CoreError) {
        let mut failed = self.failed.borrow_mut();
        if failed.is_none() {
            *failed = Some(match e {
                CoreError::IndexCorrupt { message, .. } => self.budget.explain(message.clone()),
                e => e.to_string(),
            });
        }
    }

    /// Keeps, as the first failed read when it is, that the row of entry
    /// `id` in `table` breaks the layout as a walk of the tree found it:
    /// `what`, worded as [`dir_ids`] words a row it refuses.
    pub(crate) fn out_of_layout(&self, table: &str, id: u32, what: &str) {
        self.fail(&misplaced(table, id, what));
    }

    /// Holds the rows of `dirs` in the subtree of directory `base`, below
    /// the root, to the layout, once for each `base`: each one's parent in
    /// the subtree and its own subtree inside it, each after its parent's
    /// files, and the subtrees of each directory's subdirectories filling
    /// its ids after its files, in order; and none, the directory itself
    /// included, that the scan listed without entering holding rows
    /// ([`unentered_ids`]). A verb asked about the directory reads its ids
    /// as one range, by SQL, and builds its entries' paths from their
    /// parents: a row of the range that lies outside it (a directory whose
    /// `last_id` takes in its later siblings) would have the verb count
    /// those siblings' files as the directory's, under paths that name no
    /// entry. The first row that does not hold is the failed read
    /// ([`Index::failure`]), worded as a walk of the tree words it. One
    /// pass over the subtree's rows of `dirs`, in id order; what it holds
    /// at once is the subtree's depth.
    pub(crate) fn hold_subtree(&self, base: u32) {
        if base == 0 || self.failed() || self.held_subtrees.borrow().contains(&base) {
            return;
        }
        let node = self.node(base);
        if !node.is_dir() || self.failed() {
            return;
        }
        match self.subtree_rows(base, node.files_end, node.last_id) {
            Ok(()) => self.held_subtrees.borrow_mut().push(base),
            Err(e) => self.fail(&e),
        }
    }

    /// [`Index::hold_subtree`], for a reader that fails where it does: the
    /// rows' failure as [`CoreError::IndexCorrupt`]. A read that failed
    /// before is left to the reader that made it.
    pub(crate) fn held_subtree(&self, base: u32) -> Result<(), CoreError> {
        if self.failed() {
            return Ok(());
        }
        self.hold_subtree(base);
        match self.failure() {
            Some(message) => Err(CoreError::IndexCorrupt {
                file: self.path.display().to_string(),
                message,
                budget_cut: self.budget_cut(),
            }),
            None => Ok(()),
        }
    }

    /// [`Index::hold_subtree`]'s pass over the subtree of directory `base`,
    /// whose own files end at `files_end` and subtree at `last`.
    fn subtree_rows(&self, base: u32, files_end: u32, last: u32) -> rusqlite::Result<()> {
        /// A directory the pass is inside: its id, `files_end` and
        /// `last_id`, and the id its next subdirectory must start at.
        struct Open {
            id: u32,
            files_end: u32,
            last: u32,
            next: u64,
        }
        let unfilled = |o: &Open| {
            misplaced(
                "dirs",
                o.id,
                &format!(
                    "the subtrees of its subdirectories do not fill its ids from files_end + 1 \
                     to last_id (files_end {}, last_id {})",
                    o.files_end, o.last
                ),
            )
        };
        let close = |o: Open| {
            if o.next == u64::from(o.last) + 1 {
                Ok(())
            } else {
                Err(unfilled(&o))
            }
        };
        let mut open = vec![Open {
            id: base,
            files_end,
            last,
            next: u64::from(files_end) + 1,
        }];
        let mut stmt = self.db.prepare(
            "SELECT id, parent_id, files_end, last_id, flags FROM dirs \
             WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
        )?;
        let mut rows = stmt.query([base, last])?;
        while let Some(row) = rows.next()? {
            let (id, parent, end, sub_last): (u32, Option<u32>, u32, u32) =
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
            unentered_ids(id, row.get(4)?, end, sub_last)?;
            if id == base {
                continue;
            }
            dir_ids(id, parent, end, sub_last, self.len)?;
            // `dir_ids` holds the parent of every row but the root's.
            let parent = parent.unwrap_or(0);
            while open.len() > 1 && open.last().is_some_and(|o| o.last < id) {
                if let Some(o) = open.pop() {
                    close(o)?;
                }
            }
            let Some(top) = open.last_mut() else { break };
            if parent < base || sub_last > last {
                return Err(misplaced(
                    "dirs",
                    id,
                    &format!(
                        "its parent_id {parent} and last_id {sub_last} put it outside the \
                         subtree of the entry {base}, which ends at {last}"
                    ),
                ));
            }
            if parent != top.id {
                return Err(misplaced(
                    "dirs",
                    top.id,
                    &format!(
                        "its last_id takes in id {id} as a directory, which is not a directory \
                         whose parent_id is {}",
                        top.id
                    ),
                ));
            }
            if id <= top.files_end {
                return Err(misplaced(
                    "dirs",
                    top.id,
                    &format!(
                        "its files_end takes in id {id} as a file, which is not a file whose \
                         parent_id is {}",
                        top.id
                    ),
                ));
            }
            if u64::from(id) != top.next || sub_last > top.last {
                return Err(unfilled(top));
            }
            top.next = u64::from(sub_last) + 1;
            open.push(Open {
                id,
                files_end: end,
                last: sub_last,
                next: u64::from(end) + 1,
            });
        }
        while let Some(o) = open.pop() {
            close(o)?;
        }
        Ok(())
    }

    /// Keeps the first failed read.
    pub(crate) fn fail(&self, e: &rusqlite::Error) {
        let mut failed = self.failed.borrow_mut();
        if failed.is_none() {
            *failed = Some(self.budget.explain(read_error(e)));
        }
    }

    /// A read's error `e` as the file's [`CoreError::IndexCorrupt`]: every
    /// error a statement on the file's connection meets is the file's.
    pub(crate) fn corrupt(&self, e: &rusqlite::Error) -> CoreError {
        CoreError::IndexCorrupt {
            file: self.path.display().to_string(),
            message: self.budget.explain(read_error(e)),
            budget_cut: self.budget.cut(),
        }
    }

    /// Whether the file claims pages it does not hold, and a read stopped
    /// at the budget cut to those it holds: the fact behind a failure's
    /// [`CoreError::IndexCorrupt::budget_cut`] where a verb reports
    /// [`Index::failure`].
    #[must_use]
    pub fn budget_cut(&self) -> bool {
        self.budget.cut()
    }

    /// Entry `id`'s node and name: from a block kept, or an entry read
    /// alone; read alone unless the entry read alone before it is its
    /// neighbour (a walk) or its block has been missed [`MISSES`] times;
    /// else from its block, read and kept first. `None`, with no query,
    /// once a read has failed ([`Index::failed`]): an id that neither table
    /// holds would otherwise cost a query each, and a crafted `n_entries`
    /// leaves billions of them.
    fn entry<T>(&self, id: u32, f: impl FnOnce(&(Node, Vec<u8>)) -> T) -> Option<T> {
        self.entry_through(id, None, f)
    }

    /// Reads entry `id` into the caches as [`Index::entry`] would, through
    /// the statements `held` keeps, so that a read of it that follows finds
    /// it there: the reads a walk of the scan's entries makes, each block
    /// and entry read alone with the statement it prepared for the one
    /// before, where [`TreeView::node`] prepares one for each read.
    pub(crate) fn load<'a>(&'a self, id: u32, held: &mut Held<'a>) {
        let _ = self.entry_through(id, Some(held), |_| ());
    }

    /// [`Index::entry`], its block or entry read through the statements
    /// `held` keeps, where it keeps them.
    fn entry_through<'a, T>(
        &'a self,
        id: u32,
        mut held: Option<&mut Held<'a>>,
        f: impl FnOnce(&(Node, Vec<u8>)) -> T,
    ) -> Option<T> {
        if self.failed() {
            return None;
        }
        if id >= self.len {
            self.fail(&past_count(id, self.len));
            return None;
        }
        let start = id - id % BLOCK;
        let mut blocks = self.blocks.borrow_mut();
        if let Some(at) = blocks.iter().position(|b| b.start == start) {
            // Moved first, as the block used last; a walk's reads find it
            // there, and leave the others where they are.
            if let Some(used) = blocks.get_mut(..=at) {
                used.rotate_right(1);
            }
            return blocks
                .first()
                .and_then(|block| block.entries.get((id - start) as usize))
                .map(f);
        }
        if let Some(entry) = self.singles.borrow().get(&id) {
            return Some(f(entry));
        }
        let walk = self
            .last_miss
            .replace(Some(id))
            .is_some_and(|last| last.abs_diff(id) == 1);
        let alone = !walk && {
            let mut misses = self.misses.borrow_mut();
            if misses.len() >= SINGLES {
                misses.clear();
            }
            let count = misses.entry(start).or_insert(0);
            *count = count.saturating_add(1);
            *count < MISSES
        };
        if alone {
            drop(blocks);
            match self.read_one(id, held.as_deref_mut()) {
                Ok(entry) => {
                    let found = f(&entry);
                    let mut singles = self.singles.borrow_mut();
                    let held = self.singles_bytes.get();
                    if singles_keep(singles.len(), held, entry.1.len(), self.caps.singles_bytes) {
                        self.singles_bytes.set(held.saturating_add(entry.1.len()));
                    } else {
                        singles.clear();
                        self.singles_bytes.set(entry.1.len());
                    }
                    singles.insert(id, entry);
                    return Some(found);
                }
                Err(e) => {
                    self.fail(&e);
                    return None;
                }
            }
        }
        let block = match self.read_block(start, held) {
            Ok(block) => block,
            Err(e) => {
                drop(blocks);
                self.fail(&e);
                return None;
            }
        };
        let within = blocks_kept(
            block.bytes,
            blocks.iter().map(|b| b.bytes),
            self.caps.blocks_bytes,
        );
        blocks.truncate(within);
        let found = block.entries.get((id - start) as usize).map(f);
        blocks.insert(0, block);
        found
    }

    /// Entry `id` alone, from whichever table holds it, its name within
    /// [`NAME_BYTES`]; through `held`'s statements, where it keeps them.
    fn read_one<'a>(
        &'a self,
        id: u32,
        mut held: Option<&mut Held<'a>>,
    ) -> rusqlite::Result<(Node, Vec<u8>)> {
        let mut fresh = None;
        let dir = kept(
            &self.db,
            held.as_deref_mut().map(|held| &mut held.dir),
            &mut fresh,
            || format!("SELECT {DIR_COLUMNS} FROM dirs WHERE id = ?1"),
        )?
        .query_row([id], |row| {
            Ok((
                dir_from_row(id, row, self.len)?,
                name_of("dirs", id, row.get(14)?)?,
            ))
        })
        .optional()?;
        if let Some(entry) = dir {
            return Ok(entry);
        }
        let mut fresh = None;
        kept(
            &self.db,
            held.map(|held| &mut held.file),
            &mut fresh,
            || {
                format!(
                    "SELECT {FILE_COLUMNS} FROM files AS f LEFT JOIN dirs AS d \
                     ON d.id = f.parent_id WHERE f.id = ?1"
                )
            },
        )?
        .query_row([id], |row| {
            Ok((
                file_from_row(id, row, |row| Ok((row.get(13)?, None)))?,
                name_of("files", id, row.get(14)?)?,
            ))
        })
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => missing(id, self.len),
            e => e,
        })
    }

    /// The block of ids from `start`, every id in it found in one table or
    /// the other, each name within [`NAME_BYTES`] and together within
    /// [`BLOCK_BYTES`]; through `held`'s statements, where it keeps them.
    ///
    /// Its files are read apart from `dirs`: each takes its parent's depth
    /// from the block's rows of `dirs` where the layout places the parent,
    /// in the block before it, and from a lookup of the parent's row where
    /// it lies before the block (one directory's in a sound layout, looked
    /// up once). Where a file's parent's depth cannot be read so, the block
    /// is read again with each file's row joined to its parent's, as an
    /// entry read alone takes it, so that a damaged row is refused as that
    /// read refuses it, with its message.
    fn read_block<'a>(
        &'a self,
        start: u32,
        mut held: Option<&mut Held<'a>>,
    ) -> rusqlite::Result<Block> {
        let mut apart = true;
        match self.read_block_as(start, held.as_deref_mut(), &mut apart) {
            Err(_) if !apart => self.read_block_as(start, held, &mut apart),
            read => read,
        }
    }

    /// [`Index::read_block`]'s read of the block from `start`, its files
    /// read apart from `dirs` where `apart` holds, and else each joined to
    /// its parent's row; `apart` cleared, and the read failed, where a
    /// file's parent's depth could not be read apart.
    fn read_block_as<'a>(
        &'a self,
        start: u32,
        mut held: Option<&mut Held<'a>>,
        apart: &mut bool,
    ) -> rusqlite::Result<Block> {
        let end = start.saturating_add(BLOCK).min(self.len);
        let mut slots: Vec<Option<(Node, Vec<u8>)>> = (start..end).map(|_| None).collect();
        // The depth of each directory of the block, by its id's place in it.
        let mut depths: Vec<Option<u32>> = vec![None; slots.len()];
        let mut bytes = 0usize;
        let mut put = |id: u32, entry: (Node, Vec<u8>)| {
            bytes = bytes.saturating_add(entry.1.len());
            if bytes > BLOCK_BYTES {
                return Err(layout_error(format!(
                    "the names of ids {start} to {} take more than {BLOCK_BYTES} bytes",
                    end.saturating_sub(1)
                )));
            }
            if let Some(slot) = id
                .checked_sub(start)
                .and_then(|i| slots.get_mut(i as usize))
            {
                *slot = Some(entry);
            }
            Ok(())
        };
        let mut fresh = None;
        let dirs = kept(
            &self.db,
            held.as_deref_mut().map(|held| &mut held.dirs),
            &mut fresh,
            || format!("SELECT {DIR_COLUMNS} FROM dirs WHERE id >= ?1 AND id < ?2"),
        )?;
        let mut rows = dirs.query([start, end])?;
        while let Some(row) = rows.next()? {
            let id: u32 = row.get(0)?;
            let node = dir_from_row(id, row, self.len)?;
            if let Some(depth) = id
                .checked_sub(start)
                .and_then(|i| depths.get_mut(i as usize))
            {
                *depth = Some(node.depth);
            }
            put(id, (node, name_of("dirs", id, row.get(14)?)?))?;
        }
        drop(rows);
        let joined = !*apart;
        // The statements of the files read apart, which the walk keeps;
        // the block read again joined prepares its own.
        let (held_files, mut held_depth) = match held.filter(|_| !joined) {
            Some(held) => (Some(&mut held.files), Some(&mut held.depth)),
            None => (None, None),
        };
        let mut fresh = None;
        let files = kept(&self.db, held_files, &mut fresh, || {
            if joined {
                format!(
                    "SELECT {FILE_COLUMNS} FROM files AS f LEFT JOIN dirs AS d \
                     ON d.id = f.parent_id WHERE f.id >= ?1 AND f.id < ?2"
                )
            } else {
                format!(
                    "SELECT {BLOCK_FILE_COLUMNS} FROM files AS f WHERE f.id >= ?1 AND f.id < ?2"
                )
            }
        })?;
        // The parent looked up last, before the block, and its depth.
        let mut looked: Option<(u32, Option<u32>)> = None;
        let mut rows = files.query([start, end])?;
        while let Some(row) = rows.next()? {
            let id: u32 = row.get(0)?;
            let node = if joined {
                file_from_row(id, row, |row| Ok((row.get(13)?, None)))?
            } else {
                file_from_row(id, row, |row| {
                    let read = row.get::<_, u32>(1).and_then(|parent| {
                        let inside = parent.checked_sub(start).map(|i| depths.get(i as usize));
                        match (inside.flatten(), looked) {
                            (Some(&depth), _) => Ok((depth, Some(parent))),
                            (None, Some((before, depth))) if before == parent => {
                                Ok((depth, Some(parent)))
                            }
                            (None, _) => {
                                let depth = self.depth_of(parent, held_depth.as_deref_mut())?;
                                looked = Some((parent, depth));
                                Ok((depth, Some(parent)))
                            }
                        }
                    });
                    *apart &= read.is_ok();
                    read
                })?
            };
            put(id, (node, name_of("files", id, row.get(14)?)?))?;
        }
        if let Some(gap) = slots.iter().position(Option::is_none) {
            // At most BLOCK slots.
            let gap = u32::try_from(gap).unwrap_or(BLOCK);
            return Err(missing(start + gap, self.len));
        }
        let entries: Vec<(Node, Vec<u8>)> = slots.into_iter().flatten().collect();
        let bytes = entries.iter().map(|(_, name)| name.len()).sum::<usize>();
        Ok(Block {
            start,
            bytes: u32::try_from(bytes).unwrap_or(u32::MAX),
            entries,
        })
    }

    /// The depth of directory `parent` from its row of `dirs`, the parent
    /// of a file [`Index::read_block`] reads in a block after it: `None`
    /// where it has no row, as the join of an entry read alone gives;
    /// through `held`'s statement, where it keeps one.
    fn depth_of<'a>(
        &'a self,
        parent: u32,
        held: Option<&mut Option<Statement<'a>>>,
    ) -> rusqlite::Result<Option<u32>> {
        let mut fresh = None;
        Ok(kept(&self.db, held, &mut fresh, || {
            "SELECT depth FROM dirs WHERE id = ?1".to_owned()
        })?
        .query_row([parent], |row| row.get::<_, Option<u32>>(0))
        .optional()?
        .flatten())
    }

    /// A directory's subdirectories ([`TreeView::child_dirs`]), `held`
    /// keeping the statement that reads them through `dirs_parent_name`,
    /// prepared at the first read: a walk that reads many directories'
    /// subdirectories prepares it once (`Index::first_in_path_order`).
    ///
    /// From `dirs_parent_name` where the file has it (`CHILD_DIRS`): a
    /// directory's subdirectories are rows that name it their parent, where
    /// the default hops from sibling to sibling through blocks far apart.
    /// Each must lie in the directory's ids after its own files, its
    /// subtree after the last id of the one before, so that a walk down the
    /// tree enters each subtree once whatever the index lists; the read
    /// stops at the first row that does not, so it keeps no row twice,
    /// however often a file's pages give it. A subdirectory the index leaves
    /// out is left out, as before: a verb that never reads a damaged row
    /// answers from the rows it read (P5-SEC-04), and `tree`, which lists a
    /// directory whole, finds the gap. Where a row does not follow, or the
    /// file has no such index, they are read as the default reads them, from
    /// the first after the directory's own files to each next after the last
    /// id of the one before, each a directory that names it its parent
    /// (`query::own_child`): the rows read are the subdirectories, never the
    /// rest of `dirs`, and a damaged row met on the way is the one reported.
    /// None, with no query, once a read has failed, as every entry then
    /// reads as empty.
    pub(crate) fn subdirs_in<'a>(
        &'a self,
        dir: u32,
        held: &mut Option<Statement<'a>>,
    ) -> Vec<(u32, u32)> {
        if self.failed() {
            return Vec::new();
        }
        let node = self.node(dir);
        if self.failed() || !node.is_dir() {
            return Vec::new();
        }
        if self.parents_indexed {
            let read = || -> rusqlite::Result<Option<Vec<(u32, u32)>>> {
                let stmt = match held {
                    Some(stmt) => stmt,
                    empty => empty.insert(self.db.prepare(CHILD_DIRS)?),
                };
                let mut rows = stmt.query([dir])?;
                let mut dirs: Vec<(u32, u32)> = Vec::new();
                while let Some(row) = rows.next()? {
                    let (first, last): (u32, u32) = (row.get(0)?, row.get(1)?);
                    let after = dirs.last().map_or(node.files_end, |&(_, end)| end);
                    if first <= after || last < first || last > node.last_id {
                        return Ok(None);
                    }
                    dirs.push((first, last));
                }
                Ok(Some(dirs))
            };
            match read() {
                Ok(Some(dirs)) => return dirs,
                Ok(None) => {}
                Err(e) => {
                    self.fail(&e);
                    return Vec::new();
                }
            }
        }
        let mut dirs = Vec::new();
        let mut next = node.files_end.checked_add(1);
        while let Some(id) = next.filter(|&id| id <= node.last_id) {
            if !crate::query::own_child(self, dir, id, true) {
                return Vec::new();
            }
            let last = self.node(id).last_id;
            dirs.push((id, last));
            next = last.checked_add(1);
        }
        if !fills(&dirs, node.files_end, node.last_id) {
            crate::query::unfilled(self, dir, node.files_end, node.last_id);
            return Vec::new();
        }
        dirs
    }
}

/// The reads behind [`TreeView::node`], each taken on its own, for the round
/// trip of a saved scan (`index::roundtrip`), which holds every entry to
/// the scan as each of them reads it: the caches choose one by the order of
/// the reads, so a test of the node alone reaches only some of them.
#[cfg(test)]
impl Index {
    /// Entry `id` read alone, each file joined to its parent's row, as a
    /// read that misses the caches takes it.
    pub(crate) fn read_alone(&self, id: u32) -> rusqlite::Result<(Node, Vec<u8>)> {
        self.read_one(id, None)
    }

    /// The entries of the block from `start` (a multiple of 256), its files
    /// read apart from `dirs`, as a walk over the ids reads them; or, with
    /// `joined`, each file joined to its parent's row, as the block is read
    /// again where a parent's depth cannot be read apart.
    pub(crate) fn read_in_block(
        &self,
        start: u32,
        joined: bool,
    ) -> rusqlite::Result<Vec<(Node, Vec<u8>)>> {
        let mut apart = !joined;
        let block = self.read_block_as(start, None, &mut apart)?;
        assert_eq!(apart, !joined, "the block from {start} was read joined");
        Ok(block.entries)
    }
}

impl TreeView for Index {
    fn len(&self) -> u32 {
        self.len
    }

    fn node(&self, id: u32) -> Node {
        self.entry(id, |&(node, _)| node)
            .unwrap_or_else(|| empty(id))
    }

    fn root_path(&self) -> &Path {
        &self.root
    }

    fn full_attrs(&self) -> bool {
        self.attrs == Attrs::Full
    }

    /// The root's name is its last component, as the walk names it (the
    /// whole path for `/`); the index keeps the whole path in its row.
    fn name(&self, id: u32) -> Cow<'_, [u8]> {
        if id == 0 {
            let name = self
                .root
                .file_name()
                .unwrap_or(self.root.as_os_str())
                .as_bytes();
            return Cow::Borrowed(name);
        }
        self.entry(id, |(_, name)| Cow::Owned(name.clone()))
            .unwrap_or(Cow::Borrowed(&[]))
    }

    fn as_index(&self) -> Option<(&Index, u32)> {
        Some((self, 0))
    }

    /// From the entry's `uid` and `gid` columns, NULL in a basic scan.
    fn owner(&self, id: u32) -> Option<(u32, u32)> {
        let table = if self.node(id).is_dir() {
            "dirs"
        } else {
            "files"
        };
        let owner = self
            .db
            .query_row(
                &format!("SELECT uid, gid FROM {table} WHERE id = ?1"),
                [id],
                |row| Ok((row.get::<_, Option<u32>>(0)?, row.get::<_, Option<u32>>(1)?)),
            )
            .optional();
        match owner {
            Ok(Some((Some(uid), Some(gid)))) => Some((uid, gid)),
            Ok(_) => None,
            Err(e) => {
                self.fail(&e);
                None
            }
        }
    }

    /// From `dirs.dev` and `dirs.flags`: a directory on another device than
    /// its parent's, or flagged `mount_root` (bit 6), a bind mount of its
    /// parent's device among them. A file is its own one root, on its
    /// directory's device.
    fn volume_roots(&self, dir: u32) -> Vec<crate::query::VolumeRoot> {
        const _: () = assert!(Flags::MOUNT_ROOT.bits() == 64);
        self.hold_subtree(dir);
        let node = self.node(dir);
        if !node.is_dir() {
            return crate::query::file_root(&node, self.dir_dev(node.parent))
                .into_iter()
                .collect();
        }
        let last = node.last_id;
        let read = || -> rusqlite::Result<Vec<crate::query::VolumeRoot>> {
            let mut kept = self.kept("dirs");
            let mut stmt = self.db.prepare(
                "SELECT d.id, d.last_id, d.dev, d.cum_allocated, d.cum_apparent, \
                 d.cum_du_compatible FROM dirs AS d LEFT JOIN dirs AS p ON p.id = d.parent_id \
                 WHERE d.id BETWEEN ?1 AND ?2 AND (d.id = ?1 OR p.dev IS NOT d.dev \
                 OR d.flags & 64 != 0) ORDER BY d.id",
            )?;
            stmt.query_map([dir, last], |row| {
                kept.row(0)?;
                Ok(crate::query::VolumeRoot {
                    id: row.get(0)?,
                    last: row.get(1)?,
                    dev: unsigned(row.get(2)?),
                    allocated: unsigned(row.get(3)?),
                    apparent: unsigned(row.get(4)?),
                    du_compatible: unsigned(row.get(5)?),
                })
            })?
            .collect()
        };
        read().unwrap_or_else(|e| {
            self.fail(&e);
            Vec::new()
        })
    }

    /// From `dirs.flags`: the directories flagged `subvolume` (bit 7).
    fn subvolume_roots(&self, dir: u32) -> Vec<crate::query::VolumeRoot> {
        const _: () = assert!(Flags::SUBVOLUME.bits() == 128);
        self.hold_subtree(dir);
        let last = self.node(dir).last_id;
        let read = || -> rusqlite::Result<Vec<crate::query::VolumeRoot>> {
            let mut kept = self.kept("dirs");
            let mut stmt = self.db.prepare(
                "SELECT id, last_id, dev, cum_allocated, cum_apparent, cum_du_compatible \
                 FROM dirs WHERE id BETWEEN ?1 AND ?2 AND flags & 128 != 0 ORDER BY id",
            )?;
            stmt.query_map([dir, last], |row| {
                kept.row(0)?;
                Ok(crate::query::VolumeRoot {
                    id: row.get(0)?,
                    last: row.get(1)?,
                    dev: unsigned(row.get(2)?),
                    allocated: unsigned(row.get(3)?),
                    apparent: unsigned(row.get(4)?),
                    du_compatible: unsigned(row.get(5)?),
                })
            })?
            .collect()
        };
        read().unwrap_or_else(|e| {
            self.fail(&e);
            Vec::new()
        })
    }

    /// Through the partial index `dirs_automount`, whose condition the query
    /// spells as it is.
    fn automount_points(&self, dir: u32) -> u64 {
        const _: () = assert!(AUTOMOUNT == 16384);
        self.hold_subtree(dir);
        let last = self.node(dir).last_id;
        self.db
            .query_row(
                "SELECT COUNT(*) FROM dirs WHERE id BETWEEN ?1 AND ?2 AND flags & 16384 != 0",
                [dir, last],
                |row| row.get::<_, i64>(0),
            )
            .map_or_else(
                |e| {
                    self.fail(&e);
                    0
                },
                unsigned,
            )
    }

    /// Through the partial index `files_dataless`, whose condition the query
    /// spells as it is; a later link of a dataless file counts once.
    fn dataless(&self, dir: u32) -> Dataless {
        const _: () = assert!(Flags::DATALESS.bits() == 4);
        self.hold_subtree(dir);
        let last = self.node(dir).last_id;
        self.db
            .query_row(
                &format!(
                    "SELECT COUNT(*), COALESCE(SUM(apparent), 0), \
                     COALESCE(SUM(allocated * charged), 0) FROM files \
                     WHERE id BETWEEN ?1 AND ?2 AND flags & 4 != 0 AND flags & {LATER_LINK} = 0"
                ),
                rusqlite::params![dir, last],
                |row| {
                    Ok(Dataless {
                        files: unsigned(row.get(0)?),
                        apparent: unsigned(row.get(1)?),
                        allocated: unsigned(row.get(2)?),
                    })
                },
            )
            .unwrap_or_else(|e| {
                self.fail(&e);
                Dataless::default()
            })
    }

    /// The directory's subdirectories (`Index::subdirs_in`).
    fn child_dirs(&self, dir: u32) -> Vec<(u32, u32)> {
        self.subdirs_in(dir, &mut None)
    }
}

/// Rows a page of [`Paged`] holds.
const PAGE: usize = 1024;

/// The bytes of names past which a page of [`Paged`] ends early, at the
/// row that passes them: an honest page of [`PAGE`] rows holds 1 MiB at
/// most.
const PAGE_BYTES: usize = 4 << 20;

/// The most names [`Index::files_named`] matches. Each is a parameter of
/// its statement: 256 stays well inside the lowest limit on parameters
/// `SQLite` has had (999 before 3.32) and the connection's limit on a
/// statement's length ([`SQL_LENGTH`]).
const NAMES: usize = 256;

/// A directory's row as a pass over a subtree in id order reads it: its ids
/// and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DirRow {
    /// Its id.
    pub id: u32,
    /// Its parent's id; 0 for the root.
    pub parent: u32,
    /// The id of its last own file; its own id when it has none.
    pub files_end: u32,
    /// The last id of its subtree.
    pub last_id: u32,
    /// Its name; the scan root's row holds the root's whole path.
    pub name: Vec<u8>,
}

/// A non-directory's row as such a pass reads it: its id, its parent's and
/// its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileRow {
    /// Its id.
    pub id: u32,
    /// Its parent's id.
    pub parent: u32,
    /// Its name.
    pub name: Vec<u8>,
}

/// A row [`Paged`] reads.
pub(crate) trait PagedRow: Sized {
    /// The table it is read from.
    const TABLE: &'static str;
    /// Its id.
    fn id(&self) -> u32;
    /// The bytes of its name.
    fn bytes(&self) -> usize;
    /// The row from its statement's columns, held to the layout of the
    /// subtree whose ids are `first ..= last` in a scan of `len` entries:
    /// a row whose ids break it fails, as [`dir_ids`] and [`file_ids`]
    /// refuse a row and [`crate::query::Subtree`] one outside its subtree.
    fn read(row: &Row<'_>, first: u32, last: u32, len: u32) -> rusqlite::Result<Self>;
}

impl PagedRow for DirRow {
    const TABLE: &'static str = "dirs";

    fn id(&self) -> u32 {
        self.id
    }

    fn bytes(&self) -> usize {
        self.name.len()
    }

    /// From `id, files_end, last_id, parent_id, name`.
    fn read(row: &Row<'_>, first: u32, last: u32, len: u32) -> rusqlite::Result<DirRow> {
        let id: u32 = row.get(0)?;
        let files_end: u32 = row.get(1)?;
        let last_id: u32 = row.get(2)?;
        let parent: Option<u32> = row.get(3)?;
        dir_ids(id, parent, files_end, last_id, len)?;
        let parent = parent.unwrap_or(0);
        if (id != first && parent < first) || last_id > last {
            return Err(outside("dirs", id, parent, last_id, first, last));
        }
        Ok(DirRow {
            id,
            parent,
            files_end,
            last_id,
            name: name_of("dirs", id, row.get(4)?)?,
        })
    }
}

impl PagedRow for FileRow {
    const TABLE: &'static str = "files";

    fn id(&self) -> u32 {
        self.id
    }

    fn bytes(&self) -> usize {
        self.name.len()
    }

    /// From `id, parent_id, name`.
    fn read(row: &Row<'_>, first: u32, last: u32, _len: u32) -> rusqlite::Result<FileRow> {
        let id: u32 = row.get(0)?;
        let parent: u32 = row.get(1)?;
        file_ids(id, parent)?;
        if id != first && parent < first {
            return Err(outside("files", id, parent, id, first, last));
        }
        Ok(FileRow {
            id,
            parent,
            name: name_of("files", id, row.get(2)?)?,
        })
    }
}

/// The error of a row whose parent or last id puts it outside the subtree
/// whose ids are `first ..= last`, worded as [`crate::query::Subtree`]
/// words one it reads.
fn outside(
    table: &str,
    id: u32,
    parent: u32,
    last_id: u32,
    first: u32,
    last: u32,
) -> rusqlite::Error {
    misplaced(
        table,
        id,
        &format!(
            "its parent_id {parent} and last_id {last_id} put it outside the subtree of the \
             entry {first}, which ends at {last}"
        ),
    )
}

/// The rows of one table with ids in a subtree's range, in id order, read
/// a page of [`PAGE`] at a time: a statement's rows cannot be kept beside
/// the statement, so each page is a query of its own that seeks the
/// primary key from the id after the page before. A page reads no row past
/// the id its caller says it needs ([`Paged::next_upto`]), and passing over
/// a stretch of ids ([`Paged::skip_to`]) starts the next page past it, so
/// that a stretch passed over is not read. A read that fails, or a row that
/// breaks the subtree's layout ([`PagedRow::read`]), is the index's failed
/// read ([`Index::failure`]) and ends the rows, as every read ends once one
/// has failed. So is a row a page gives outside the ids it asked for, or
/// not after the row before it ([`read_page`]), which a file whose pages
/// lead back to earlier ones gives: each page then starts past the start of
/// the one before, so the rows end after at most one page for each id of
/// the range, each a statement held to the step budget, however the file's
/// pages lie and however the caller passes over ids.
#[derive(Debug)]
pub(crate) struct Paged<'a, T> {
    index: &'a Index,
    /// The statement, its range `?1 ..= ?2` still to bind and its other
    /// parameters bound; `None` once the rows have ended.
    stmt: Option<Statement<'a>>,
    /// The subtree's first id.
    first: u32,
    /// The subtree's last id.
    last: u32,
    /// The id the next page starts at: every row before it has been read.
    from: u32,
    /// The rows read and not yet taken.
    page: VecDeque<T>,
}

impl<'a, T: PagedRow> Paged<'a, T> {
    /// The rows of `sql` over the subtree whose ids are `first ..= last`,
    /// `names` bound from `?3`.
    fn new(index: &'a Index, sql: &str, first: u32, last: u32, names: &[&[u8]]) -> Paged<'a, T> {
        let prepare = || -> rusqlite::Result<Statement<'a>> {
            let mut stmt = index.db.prepare(sql)?;
            for (at, name) in names.iter().enumerate() {
                stmt.raw_bind_parameter(at + 3, name)?;
            }
            Ok(stmt)
        };
        let stmt = if index.failed() {
            None
        } else {
            prepare().map_err(|e| index.fail(&e)).ok()
        };
        Paged {
            index,
            stmt,
            first,
            last,
            from: first,
            page: VecDeque::new(),
        }
    }

    /// The next row, when its id is at most `upto`: no row past `upto` is
    /// read for it.
    pub(crate) fn next_upto(&mut self, upto: u32) -> Option<T> {
        if self.page.is_empty() {
            self.fill(upto);
        }
        if self.page.front().is_some_and(|row| row.id() <= upto) {
            self.page.pop_front()
        } else {
            None
        }
    }

    /// The id of the last row read and not yet taken.
    pub(crate) fn reach(&self) -> Option<u32> {
        self.page.back().map(PagedRow::id)
    }

    /// Passes over the rows before id `id`: those of the page read, and,
    /// unless the page still holds one at or after it, those the next page
    /// would have started with.
    pub(crate) fn skip_to(&mut self, id: u32) {
        while self.page.front().is_some_and(|row| row.id() < id) {
            self.page.pop_front();
        }
        if self.page.is_empty() {
            self.from = self.from.max(id);
        }
    }

    /// Reads the next page, up to id `upto`: a page short of [`PAGE`] rows
    /// and of [`PAGE_BYTES`] has read every row to there, and the last one
    /// every row.
    fn fill(&mut self, upto: u32) {
        let Some(stmt) = self.stmt.as_mut() else {
            return;
        };
        if self.from > self.last || self.index.failed() {
            self.stmt = None;
            return;
        }
        let to = upto.min(self.last);
        if self.from > to {
            return;
        }
        let range = (self.first, self.last, self.index.len);
        match read_page(stmt, self.from, to, range, &mut self.page) {
            Ok(full) => {
                // Past the page's last row, which `read_page` holds at or
                // after `from`, or past `to`, which is not before it: after
                // `from` either way.
                let next = match full {
                    Some(last) => last.checked_add(1),
                    None => to.checked_add(1),
                };
                match next.filter(|&next| next <= self.last) {
                    Some(next) => self.from = next,
                    None => self.stmt = None,
                }
            }
            Err(e) => {
                self.index.fail(&e);
                self.page.clear();
                self.stmt = None;
            }
        }
    }
}

/// Reads into `page` the rows of `stmt` from id `from` to `to`, at most
/// [`PAGE`] (its `LIMIT`) and up to the one whose name passes
/// [`PAGE_BYTES`], each held to the layout of the subtree `range` gives
/// (its first and last ids, and the scan's entry count), and to the range
/// and order asked for: a row before `from` or past `to`, or not after the
/// row before it, fails the read. `SQLite` checks a row against the upper
/// bound alone once it has sought the lower, so a file whose pages lead
/// back to earlier ones gives rows of lower ids after the last it held in
/// order. When the page is full, so that rows may follow its last, the id
/// of its last row, at or after `from`.
fn read_page<T: PagedRow>(
    stmt: &mut Statement<'_>,
    from: u32,
    to: u32,
    (first, last, len): (u32, u32, u32),
    page: &mut VecDeque<T>,
) -> rusqlite::Result<Option<u32>> {
    stmt.raw_bind_parameter(1, from)?;
    stmt.raw_bind_parameter(2, to)?;
    let mut rows = stmt.raw_query();
    let (mut n, mut bytes) = (0, 0usize);
    let mut before: Option<u32> = None;
    while let Some(row) = rows.next()? {
        let row = T::read(row, first, last, len)?;
        let id = row.id();
        if let Some(before) = before.filter(|&before| id <= before) {
            return Err(misplaced(
                T::TABLE,
                id,
                &format!("a read in id order gave it after row {before}"),
            ));
        }
        if id < from || id > to {
            return Err(misplaced(
                T::TABLE,
                id,
                &format!("a read of ids {from} to {to} gave it"),
            ));
        }
        before = Some(id);
        bytes = bytes.saturating_add(row.bytes());
        page.push_back(row);
        n += 1;
        if bytes > PAGE_BYTES {
            return Ok(Some(id));
        }
    }
    Ok(before.filter(|_| n == PAGE))
}

impl<T: PagedRow> Iterator for Paged<'_, T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.next_upto(u32::MAX)
    }
}

impl Index {
    /// The directories of the subtree whose ids are `first ..= last` (the
    /// subtree of directory `first`), in id order: each one's ids and name.
    pub(crate) fn dirs_in(&self, first: u32, last: u32) -> Paged<'_, DirRow> {
        Paged::new(
            self,
            &format!(
                "SELECT id, files_end, last_id, parent_id, name FROM dirs \
                 WHERE id BETWEEN ?1 AND ?2 ORDER BY id LIMIT {PAGE}"
            ),
            first,
            last,
            &[],
        )
    }

    /// The non-directories of that subtree whose name is one of `names`,
    /// byte for byte, in id order: each one's id and name. No index holds
    /// the names, so a page reads every row of the ids it covers and keeps
    /// those of the names. `None` for more than [`NAMES`] names, which a
    /// statement does not take.
    pub(crate) fn files_named(
        &self,
        first: u32,
        last: u32,
        names: &[&[u8]],
    ) -> Option<Paged<'_, FileRow>> {
        if names.len() > NAMES {
            return None;
        }
        let mut params = String::new();
        for at in 0..names.len() {
            let sep = if at == 0 { "" } else { ", " };
            let _ = write!(params, "{sep}?{}", at + 3);
        }
        Some(Paged::new(
            self,
            &format!(
                "SELECT id, parent_id, name FROM files \
                 WHERE id BETWEEN ?1 AND ?2 AND name IN ({params}) ORDER BY id LIMIT {PAGE}"
            ),
            first,
            last,
            names,
        ))
    }
}

/// A directory's node from its `dirs` row, as [`Index::read_block`] selects
/// it (`id` first), in a scan of `len` entries; a row whose ids break the
/// layout fails ([`dir_ids`]).
fn dir_from_row(id: u32, row: &Row<'_>, len: u32) -> rusqlite::Result<Node> {
    let flags: u32 = row.get(12)?;
    let parent: Option<u32> = row.get(3)?;
    let files_end: u32 = row.get(2)?;
    let last_id: u32 = row.get(1)?;
    dir_ids(id, parent, files_end, last_id, len)?;
    Ok(Node {
        id,
        parent: parent.unwrap_or(0),
        depth: row.get(4)?,
        kind: Kind::Dir,
        allocated: unsigned(row.get(6)?),
        apparent: unsigned(row.get(5)?),
        file_count: unsigned(row.get(7)?),
        // The directory itself beside its subdirectories; a count no writer
        // gives (negative) saturates rather than overflow.
        dir_count: unsigned(row.get(8)?).saturating_add(1),
        mtime_ns: row.get(9)?,
        max_mtime_ns: row.get(11)?,
        ctime_ns: ctime_of(row.get(10)?),
        atime_ns: row.get(15)?,
        btime_ns: row.get(16)?,
        mode: row.get(17)?,
        nlink: 0,
        charged: true,
        linked_away: false,
        flags: Flags::from_bits_truncate(flags),
        upper_bound: flags & UPPER_BOUND != 0,
        unreadable: row.get(13)?,
        automount: flags & AUTOMOUNT != 0,
        files_end,
        last_id,
    })
}

/// The kind a `files` row's text names, as [`file_from_row`] reads it:
/// matched where the row holds it, with no copy of the text. A value that
/// is not text, or not UTF-8, fails as a `String`'s read of it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KindText {
    File,
    Symlink,
    Dir,
    /// Any other text, read as [`Kind::Unknown`].
    Other,
}

impl FromSql for KindText {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<KindText> {
        Ok(match value.as_str()? {
            "file" => KindText::File,
            "symlink" => KindText::Symlink,
            "dir" => KindText::Dir,
            _ => KindText::Other,
        })
    }
}

/// A non-directory's node from its `files` row and its parent's depth, as
/// [`Index::read_block`] selects them (`id` first), each column read once;
/// the depth as `parent_depth` reads it from the row: its joined column, or
/// apart, with the `parent_id` that read took from the row (none where it
/// took none). A row whose parent is not before it fails, as a directory's
/// does ([`dir_ids`]), and so does a row of kind `dir`: `files` holds no
/// directory, and a node read as one would be listed, sized and walked as
/// a directory with no row of `dirs`.
fn file_from_row(
    id: u32,
    row: &Row<'_>,
    parent_depth: impl FnOnce(&Row<'_>) -> rusqlite::Result<(Option<u32>, Option<u32>)>,
) -> rusqlite::Result<Node> {
    let flags: u32 = row.get(12)?;
    let kind: KindText = row.get(11)?;
    let (parent_depth, parent) = parent_depth(row)?;
    let parent: u32 = match parent {
        Some(parent) => parent,
        None => row.get(1)?,
    };
    file_ids(id, parent)?;
    if kind == KindText::Dir {
        return Err(misplaced(
            "files",
            id,
            "its kind is dir, and files holds no directory",
        ));
    }
    let allocated = own_size("files", id, "allocated", row.get(3)?)?;
    let apparent = own_size("files", id, "apparent", row.get(2)?)?;
    let mtime_ns = row.get(5)?;
    Ok(Node {
        id,
        parent,
        // Saturating: the parent's depth is its row's, which nothing
        // checks against the rows above it.
        depth: if id == 0 {
            0
        } else {
            parent_depth.map_or(0, |d| d.saturating_add(1))
        },
        kind: match kind {
            KindText::File => Kind::File,
            KindText::Symlink => Kind::Symlink,
            KindText::Dir | KindText::Other => Kind::Unknown,
        },
        allocated,
        apparent,
        file_count: 1,
        dir_count: 0,
        mtime_ns,
        max_mtime_ns: mtime_ns,
        ctime_ns: ctime_of(row.get(6)?),
        atime_ns: row.get(7)?,
        btime_ns: row.get(8)?,
        mode: row.get(9)?,
        // None where the scan recorded none, which a node reads as 0.
        nlink: row.get::<_, Option<u32>>(10)?.unwrap_or(0),
        charged: charged(id, row.get(4)?)?,
        linked_away: flags & LATER_LINK != 0,
        flags: Flags::from_bits_truncate(flags),
        upper_bound: false,
        unreadable: false,
        automount: false,
        files_end: id,
        last_id: id,
    })
}

/// The size `value` of entry `id`'s own row of `table`, its `what`: a
/// negative one is refused, as `scans --check` refuses it. No scan writes
/// one, where a directory's totals, whose sums may pass 2^63, are stored as
/// the signed value with the same bits.
pub(crate) fn own_size(table: &str, id: u32, what: &str, value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value)
        .map_err(|_| misplaced(table, id, &format!("its {what} {value} is negative")))
}

/// Whether file `id` is charged its bytes, as its row's `charged` says:
/// 0 or 1, and nothing else.
pub(crate) fn charged(id: u32, value: i64) -> rusqlite::Result<bool> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => {
            let what = format!("its charged {value} is neither 0 nor 1");
            Err(misplaced("files", id, &what))
        }
    }
}

/// Whether an error kept the scan from reading directory `id` whole, as its
/// row's `errors` says: NULL, or the error's number, which is above 0.
pub(crate) fn unread(id: u32, errors: Option<i64>) -> rusqlite::Result<bool> {
    match errors {
        None => Ok(false),
        Some(1..=0x7fff_ffff) => Ok(true),
        Some(errors) => {
            let what = format!("its errors {errors} is no error number");
            Err(misplaced("dirs", id, &what))
        }
    }
}

/// A node's change time from its row: [`CTIME_UNKNOWN`] where the scan
/// recorded none (NULL, an import).
fn ctime_of(ctime: Option<i64>) -> i64 {
    ctime.unwrap_or(CTIME_UNKNOWN)
}

/// Refuses the row of directory `id` unless its ids keep the layout every
/// index is written in (`docs/index-format.md`, Ids): numbered in pre-order,
/// so it has a parent and the parent comes before it (the root's own
/// `parent_id` is not checked), and its own files end at `files_end` and its
/// subtree at `last_id`, within the scan's `len` entries. An index may come
/// from anyone (SECURITY.md), and the queries that climb to the root or walk
/// a subtree end on these terms alone: a parent cycle would climb for ever,
/// and a subtree that ends before it starts or past the scan would count
/// wrong or read for ever. Whether a row nests inside its parent's subtree
/// is not checked: it needs the parent's row, and no query needs it to end.
pub(crate) fn dir_ids(
    id: u32,
    parent: Option<u32>,
    files_end: u32,
    last_id: u32,
    len: u32,
) -> rusqlite::Result<()> {
    if id != 0 && parent.is_none_or(|parent| parent >= id) {
        let what = match parent {
            Some(parent) => format!("its parent_id {parent} is not below its id"),
            None => "its parent_id is NULL, which only the root's may be".to_owned(),
        };
        return Err(misplaced("dirs", id, &what));
    }
    if !(id <= files_end && files_end <= last_id && last_id < len) {
        return Err(misplaced(
            "dirs",
            id,
            &format!(
                "id <= files_end <= last_id < n_entries fails (files_end {files_end}, \
                 last_id {last_id}, n_entries {len})"
            ),
        ));
    }
    Ok(())
}

/// The flags of a directory the scan listed without entering: an exclude
/// kept the walk out of it (bits 10 and 11; bit 13 goes with bit 10), or it
/// is an automount point the kernel had not mounted (bit 14). Every writer
/// sets them on a directory the walk skipped alone, which it never reads,
/// and the importer on one with nothing under it.
const UNENTERED: u32 = EXCLUDED | EXCLUDED_CACHE | AUTOMOUNT;

/// Refuses the row of directory `id`, whose flags are `flags`, when they
/// say the scan listed it without entering it ([`UNENTERED`]) and its
/// `files_end` or `last_id` puts rows under it: rows no scan wrote, which
/// a verb would count in the totals above it, and which `clean`'s walk,
/// leaving such a directory out of what it compares with the rows, would
/// never compare with the tree.
pub(crate) fn unentered_ids(
    id: u32,
    flags: u32,
    files_end: u32,
    last_id: u32,
) -> rusqlite::Result<()> {
    if flags & UNENTERED != 0 && (files_end != id || last_id != id) {
        return Err(misplaced(
            "dirs",
            id,
            &format!(
                "the scan listed it without entering it, yet its files_end {files_end} and \
                 last_id {last_id} put rows under it"
            ),
        ));
    }
    Ok(())
}

/// A row of `dirs` or `files` as a pass in id order holds it to where the
/// rows before it place it ([`Nesting`]): its id, its parent, and a
/// directory's `files_end` and `last_id`.
pub(crate) struct Placed {
    pub(crate) id: u32,
    pub(crate) parent: Option<u32>,
    pub(crate) dir: Option<(u32, u32)>,
}

/// The directories whose subtrees hold the id a pass over the rows in id
/// order has reached, from the pass's first row, the innermost last: each
/// row the pass reads must lie where they place it, its parent the
/// innermost, a file up to that one's `files_end`, a directory after it
/// with its subtree inside that one's. A pass may read every row (`scans
/// --check`) or some of them (the directories alone, held to no
/// `files_end`, or those and the files of some names), and holds each it
/// reads: a directory whose `last_id` takes in a later sibling fails at the
/// first row of the sibling's that the pass reads, whose parent it is not.
pub(crate) struct Nesting {
    /// The id of the pass's first row, which nothing before it places.
    first: u32,
    /// Each open directory's id, `files_end` and `last_id`.
    open: Vec<(u32, u32, u32)>,
    /// Whether a row is held to its parent's `files_end`: not by a pass
    /// over the directories alone, which reads no file by it.
    files: bool,
}

impl Nesting {
    /// A pass whose first row is `first`'s.
    pub(crate) fn new(first: u32) -> Nesting {
        Nesting {
            first,
            open: Vec::new(),
            files: true,
        }
    }

    /// A pass over the directories alone, whose first row is `first`'s:
    /// each held to its parent and to its parent's `last_id`.
    pub(crate) fn dirs_only(first: u32) -> Nesting {
        Nesting {
            files: false,
            ..Nesting::new(first)
        }
    }

    /// Holds `row`, the next the pass reads, to where the open directories
    /// place it, and opens it when it is a directory.
    pub(crate) fn hold(&mut self, row: &Placed) -> rusqlite::Result<()> {
        let id = row.id;
        let table = if row.dir.is_some() { "dirs" } else { "files" };
        while self.open.last().is_some_and(|&(_, _, last)| last < id) {
            self.open.pop();
        }
        let what = match (self.open.last(), row.dir) {
            (None, _) if id == self.first => None,
            (None, _) if self.first == 0 => Some("it lies past the root's last_id".to_owned()),
            (None, _) => Some(format!("it lies past the last_id of entry {}", self.first)),
            (Some(&(parent, ..)), _) if row.parent != Some(parent) => Some(format!(
                "its parent_id {} is not {parent}, the directory whose subtree its id lies in",
                row.parent
                    .map_or_else(|| "NULL".to_owned(), |p| p.to_string())
            )),
            (Some(&(_, files_end, _)), None) if self.files && id > files_end => Some(format!(
                "it is a file past its parent's files_end, {files_end}"
            )),
            (Some(&(_, files_end, _)), Some(_)) if self.files && id <= files_end => Some(format!(
                "it is a directory that its parent's files_end, {files_end}, takes in as a file"
            )),
            (Some(&(.., end)), Some((_, last))) if last > end => {
                Some(format!("its last_id {last} is past its parent's, {end}"))
            }
            _ => None,
        };
        if let Some(what) = what {
            return Err(misplaced(table, id, &what));
        }
        if let Some((files_end, last)) = row.dir {
            self.open.push((id, files_end, last));
        }
        Ok(())
    }
}

/// Refuses the row of file `id` unless its parent comes before it, as a
/// directory's must ([`dir_ids`]). A scan of a single file stores the file
/// as the root, whose `parent_id` is not checked.
pub(crate) fn file_ids(id: u32, parent: u32) -> rusqlite::Result<()> {
    if id != 0 && parent >= id {
        return Err(misplaced(
            "files",
            id,
            &format!("its parent_id {parent} is not below its id"),
        ));
    }
    Ok(())
}

/// The error of a row whose ids break the layout: `SQLITE_CORRUPT`, which
/// the verb reports as `index_corrupt`.
pub(crate) fn misplaced(table: &str, id: u32, what: &str) -> rusqlite::Error {
    layout_error(format!("{table} row {id}: {what}"))
}

/// `name`, entry `id`'s in `table` (`dirs` or `files`), refused past
/// [`NAME_BYTES`] or when it is no name a directory lists ([`not_a_name`]);
/// the root's row (id 0) holds the root's whole path, held by
/// [`NAME_LENGTH`] alone and, when the index is opened, by `Index::open`.
pub(crate) fn name_of(table: &str, id: u32, name: Vec<u8>) -> rusqlite::Result<Vec<u8>> {
    name_fits(table, id, &name)?;
    Ok(name)
}

/// Whether `name`, entry `id`'s in `table`, is one, as [`name_of`] holds
/// it, for a read that borrows it.
pub(crate) fn name_fits(table: &str, id: u32, name: &[u8]) -> rusqlite::Result<()> {
    name_length(table, id, name)?;
    match not_a_name(name) {
        Some(why) if id != 0 => Err(misplaced(table, id, &format!("its name {why}"))),
        _ => Ok(()),
    }
}

/// Whether `name`, entry `id`'s in `table`, fits [`NAME_BYTES`], and no
/// more: for the staleness sweep alone, which reads a name no directory
/// lists to count its subtree changed ([`crate::check::sweep`]).
pub(crate) fn name_length(table: &str, id: u32, name: &[u8]) -> rusqlite::Result<()> {
    if id != 0 && name.len() > NAME_BYTES {
        return Err(misplaced(
            table,
            id,
            &format!(
                "its name takes {} bytes, more than {NAME_BYTES}",
                name.len()
            ),
        ));
    }
    Ok(())
}

/// Why `name` is no name a directory listing returns, which no scan writes
/// and the importer refuses (SECURITY.md): empty, `.` or `..`, or holding
/// a `/`. Joined to a path, such a name would name another entry than the
/// row describes: the directory itself, its parent, or one further down.
/// `None` for a name. A NUL, which no listing returns either, names no
/// entry a system call reaches; `scans --check` refuses it
/// ([`crate::check::checked`]).
pub(crate) fn not_a_name(name: &[u8]) -> Option<&'static str> {
    if name.is_empty() {
        Some("is empty")
    } else if name == b"." || name == b".." {
        Some("is . or ..")
    } else if name.contains(&b'/') {
        Some("holds a /")
    } else {
        None
    }
}

/// `root`, a scan's root as `scan_meta` holds it, refused when it is no
/// root a scan saves ([`not_a_root`]), and read without its `.`
/// components: v0.4.0 saved the root of an import as the file gave it
/// (`/srv/./data`, or `.` made absolute as `/cwd/.`), and it names the
/// directory it does without them.
fn held_root(root: Vec<u8>) -> Result<Vec<u8>, String> {
    match not_a_root(&root) {
        Some(why) => Err(format!(
            "scan_meta.root {:?} {why}",
            String::from_utf8_lossy(&root)
        )),
        None if root.split(|&b| b == b'/').any(|part| part == b".") => {
            let mut held = Vec::with_capacity(root.len());
            for part in root
                .split(|&b| b == b'/')
                .filter(|part| !part.is_empty() && *part != b".")
            {
                held.push(b'/');
                held.extend_from_slice(part);
            }
            if held.is_empty() {
                held.push(b'/');
            }
            Ok(held)
        }
        None => Ok(root),
    }
}

/// Why `root`, a scan's root as `scan_meta` holds it, is no root a scan
/// saves: not absolute, or holding a NUL or a `..` component. A scan saves
/// its root resolved, and an import makes its root absolute and normal;
/// every path a verb gives is the root joined to names, which would
/// otherwise name another directory than the scan's. `None` for a root.
pub(crate) fn not_a_root(root: &[u8]) -> Option<&'static str> {
    if root.first() != Some(&b'/') {
        Some("is not absolute")
    } else if root.contains(&0) {
        Some("holds a NUL byte")
    } else if root.split(|&b| b == b'/').any(|part| part == b"..") {
        Some("holds a .. component")
    } else {
        None
    }
}

/// Refuses a row of `scan_errors` whose `dir_id`, `dir`, names no row of
/// `dirs` (`is_dir`): the entry would be named under a file, or under the
/// root for an id no row holds.
pub(crate) fn error_dir(dir: u32, is_dir: bool) -> rusqlite::Result<()> {
    if is_dir {
        Ok(())
    } else {
        Err(layout_error(format!(
            "scan_errors: its row for dir_id {dir} names no directory"
        )))
    }
}

/// `name`, in `scan_errors`, of an entry directory `dir` listed but could
/// not examine: refused past [`NAME_BYTES`], or when it is no name
/// ([`not_a_name`]), as every name below the root.
pub(crate) fn error_name(dir: u32, name: Vec<u8>) -> rusqlite::Result<Vec<u8>> {
    if name.len() > NAME_BYTES {
        return Err(layout_error(format!(
            "scan_errors: a name directory {dir} listed takes {} bytes, more than {NAME_BYTES}",
            name.len()
        )));
    }
    if let Some(why) = not_a_name(&name) {
        return Err(layout_error(format!(
            "scan_errors: a name directory {dir} listed {why}"
        )));
    }
    Ok(name)
}

/// What `read` returns, read with the connection's longest string or BLOB
/// raised to [`VALUE_LENGTH`] and put back to [`NAME_LENGTH`] after: for
/// `scan_volumes`, whose mount points and options can pass `NAME_LENGTH`
/// (overlay mounts list their layers in their options), as `scan_meta`'s
/// values can. The read keeps no more than the file holds ([`Kept`]).
pub(crate) fn long_values<T>(
    db: &Connection,
    read: impl FnOnce() -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, VALUE_LENGTH)?;
    let out = read();
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, NAME_LENGTH)?;
    out
}

/// The error of id `id`, below the scan's `len` entries, which neither
/// table holds: the ids run from 0 with none left out.
pub(crate) fn missing(id: u32, len: u32) -> rusqlite::Error {
    layout_error(format!(
        "no row of dirs or files has id {id}, below n_entries {len}"
    ))
}

/// The error of id `id`, at or past the scan's `len` entries, which a row
/// named (a parent, a hard link's first link, an entry a lookup found):
/// the ids stop below `n_entries`.
pub(crate) fn past_count(id: u32, len: u32) -> rusqlite::Error {
    layout_error(format!(
        "a row names id {id}, which is not below n_entries {len}"
    ))
}

/// What a read that keeps every row it reads holds ([`Index::kept`]),
/// counted against the bytes the file holds: each row's names and text
/// values (a file's `kind`, a volume's mount point, type and options), and
/// [`ROW_BYTES`] for the rest of it. The rows an honest file gives such a
/// read are rows it holds, each once, so they never take more; a file whose
/// rows share one overflow chain, or whose pages lead back to one another,
/// can give a read many times its size, and the read is refused once they
/// pass it. What the read keeps of a row in memory is more than it counts
/// (a directory of the scan a rescan starts from takes 64 bytes beside its
/// name), so a file of short names can make such a read hold about ten to
/// twenty times its size before it is refused: linear in the file, and
/// within the step budget.
pub(crate) struct Kept {
    /// The table the read keeps rows of.
    table: &'static str,
    /// The bytes the file holds.
    held: u64,
    /// The bytes counted so far.
    taken: u64,
}

impl Kept {
    /// Counts a row whose names and values take `bytes`: an error once the
    /// rows counted take more than the file holds.
    pub(crate) fn row(&mut self, bytes: usize) -> rusqlite::Result<()> {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        self.taken = self.taken.saturating_add(bytes).saturating_add(ROW_BYTES);
        if self.taken > self.held {
            return Err(layout_error(format!(
                "the rows read of {} take more than the {} bytes the file holds",
                self.table, self.held
            )));
        }
        Ok(())
    }
}

/// The error of rows that break the layout, as `message` says:
/// `SQLITE_CORRUPT`, which the verb reports as `index_corrupt`.
pub(crate) fn layout_error(message: String) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
        Some(message),
    )
}

/// The scan's entry count from `scan_meta.n_entries`, `entries`: 0 where it
/// does not fit a `u32` (every row then fails its read), and refused past
/// the highest id + 1. Ids run from 0 with none left out, so the highest
/// is one less than the count: a count past it would have every walk over
/// the ids ask for rows that no table holds.
fn entry_count(db: &Connection, entries: i64) -> Result<u32, String> {
    let ids = highest_id(db).map_err(|e| e.to_string())?.saturating_add(1);
    if entries > ids {
        return Err(format!(
            "scan_meta.n_entries {entries} is more than the highest id + 1 ({ids})"
        ));
    }
    Ok(u32::try_from(entries).unwrap_or(0))
}

/// The highest id in `dirs` and `files`, -1 when both are empty: each
/// table's `max(id)`, which `SQLite` reads from the end of the table's key.
fn highest_id(db: &Connection) -> rusqlite::Result<i64> {
    let mut highest = -1;
    for table in ["dirs", "files"] {
        let max: Option<i64> =
            db.query_row(&format!("SELECT max(id) FROM {table}"), [], |row| {
                row.get(0)
            })?;
        highest = highest.max(max.unwrap_or(-1));
    }
    Ok(highest)
}

/// How a volume compares names: without case, in NFC, or both.
#[derive(Debug, Clone, Copy)]
struct Fold {
    case: bool,
    nfc: bool,
}

impl Fold {
    /// `name` in the form the volume compares: NFC, then lower case, for a
    /// name that is UTF-8; ASCII lower case for one that is not.
    fn apply(self, name: &[u8]) -> Cow<'_, [u8]> {
        match std::str::from_utf8(name) {
            Ok(text) => {
                let mut text: String = if self.nfc {
                    text.nfc().collect()
                } else {
                    text.to_owned()
                };
                // Each character's own lower case, not str::to_lowercase,
                // which spells a final sigma differently.
                if self.case {
                    text = text.chars().flat_map(char::to_lowercase).collect();
                }
                Cow::Owned(text.into_bytes())
            }
            Err(_) if self.case => Cow::Owned(name.to_ascii_lowercase()),
            Err(_) => Cow::Borrowed(name),
        }
    }
}

/// The node a failed read leaves: an empty file.
fn empty(id: u32) -> Node {
    Node {
        id,
        parent: 0,
        depth: 0,
        kind: Kind::Unknown,
        allocated: 0,
        apparent: 0,
        file_count: 0,
        dir_count: 0,
        mtime_ns: 0,
        max_mtime_ns: 0,
        ctime_ns: 0,
        atime_ns: None,
        btime_ns: None,
        mode: None,
        nlink: 0,
        charged: true,
        linked_away: false,
        flags: Flags::empty(),
        upper_bound: false,
        unreadable: false,
        automount: false,
        files_end: id,
        last_id: id,
    }
}

/// The read-only, immutable URI of `path`: every byte but the unreserved
/// ones and `/` percent-encoded, so `?`, `#` and `%` in a name stay in the
/// path.
pub(crate) fn uri(path: &Path) -> String {
    let mut uri = String::from("file:");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            uri.push(char::from(b));
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    uri
}

/// A connection to the index at `name`, read-only and immutable, under
/// what it runs before its first statement ([`harden`]); its schema not yet
/// loaded. `SQLite` resolves a symbolic link at any component of a name it
/// opens (`unixFullPathname`); `SQLITE_OPEN_NOFOLLOW` refuses the name
/// instead (`SQLITE_CANTOPEN_SYMLINK`), and `SQLite` opens the last
/// component `O_NOFOLLOW` in any case. macOS's `/dev/fd/N` holds no link:
/// `lstat` reports `fdesc`'s node as the open file itself.
fn connect(name: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        uri(name),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    harden(&db)?;
    Ok(db)
}

/// How [`Index::opened`] opens a scan: `SQLite`'s open under
/// [`OPEN_DEADLINE`], given the descriptor's name where the platform has
/// one. A test shortens the deadline, hands `SQLite` the path as Linux
/// does, makes the descriptor's name fail, counts its parked opens apart
/// under a cap of its own, swaps the file at the path before or after
/// `SQLite`'s open, or lowers the caches' byte caps.
pub(crate) struct Opening {
    /// How long `SQLite`'s open may take.
    pub(crate) deadline: Duration,
    /// Whether `SQLite` is handed the path even where the descriptor has a
    /// name.
    pub(crate) by_name: bool,
    /// The descriptor's name ([`duscope_walk::descriptor_path`]).
    pub(crate) name: Namer,
    /// The opens abandoned at their deadline that have not returned.
    pub(crate) parked: &'static Parked,
    /// What runs between the check and `SQLite`'s open.
    pub(crate) before: Option<Box<dyn Fn() + Send>>,
    /// What runs between `SQLite`'s open and the budget's.
    pub(crate) after: Option<Box<dyn Fn() + Send>>,
    /// The caches' byte caps.
    pub(crate) caps: Caps,
}

/// What names an open descriptor for `SQLite`
/// ([`duscope_walk::descriptor_path`]).
pub(crate) type Namer = fn(&std::fs::File) -> std::io::Result<Option<PathBuf>>;

impl Default for Opening {
    fn default() -> Opening {
        Opening {
            deadline: OPEN_DEADLINE,
            by_name: false,
            name: duscope_walk::descriptor_path,
            parked: &PARKED,
            before: None,
            after: None,
            caps: Caps::default(),
        }
    }
}

/// How an [`Index`] was opened, for a second connection to it.
#[derive(Clone, Copy)]
struct Reopen {
    deadline: Duration,
    by_name: bool,
    name: Namer,
    parked: &'static Parked,
}

impl Reopen {
    /// The [`Opening`] of a second connection: as the first, without its
    /// hooks.
    fn opening(self) -> Opening {
        Opening {
            deadline: self.deadline,
            by_name: self.by_name,
            name: self.name,
            parked: self.parked,
            ..Opening::default()
        }
    }
}

impl std::fmt::Debug for Reopen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reopen")
            .field("deadline", &self.deadline)
            .field("by_name", &self.by_name)
            .finish_non_exhaustive()
    }
}

/// The opens of saved scans abandoned at their deadline whose thread has
/// not yet returned, and how many a process holds before it refuses the
/// next open at once ([`in_time`]).
#[derive(Debug)]
pub(crate) struct Parked {
    opens: AtomicUsize,
    most: usize,
}

impl Parked {
    /// None parked, and at most `most`.
    pub(crate) const fn new(most: usize) -> Parked {
        Parked {
            opens: AtomicUsize::new(0),
            most,
        }
    }

    /// The opens parked now.
    pub(crate) fn opens(&self) -> usize {
        self.opens.load(Ordering::SeqCst)
    }
}

/// The opens a process may leave parked at the same time before it refuses
/// the next one at once: 1,024, with no bound on how many park in all. An
/// open parks only where `SQLite` is handed the path
/// (Linux) and a FIFO was renamed there between the check and `SQLite`'s
/// open, a race won once for each; macOS hands it the checked descriptor's
/// name, which never waits. Before the cap, each parked open held the
/// checked file's descriptor, so the process stopped opening anything at
/// `RLIMIT_NOFILE`, 1,024 by default on Linux: the cap asks as many won
/// races before it refuses, and refuses only the opens of saved scans, the
/// file a save writes on Linux among them. A
/// parked open holds its thread, whose stack is reserved at
/// [`OPEN_STACK`] and of which it has touched what `SQLite`'s open used
/// before `open(2)` blocked, and `SQLite`'s half-made connection, 3 KB of
/// its heap: about 21 KiB resident each on macOS, 3 MB of the 256 MiB
/// heap ([`HEAP_LIMIT`]) and about 25 MB in all at the cap. A save's setup
/// parked on a FIFO at its journal's name (`writer.rs` `connect_path`)
/// holds more: `SQLite`'s whole connection to the file, one descriptor and
/// about 59 KiB of its heap, about 73 KiB resident on macOS.
const PARKED_OPENS: usize = 1024;

/// The process's parked opens ([`Parked`]).
pub(super) static PARKED: Parked = Parked::new(PARKED_OPENS);

/// The stack of the thread `SQLite`'s open runs on: 2 MiB, Rust's
/// default, whatever `RUST_MIN_STACK` says. `SQLite` resolves the links of
/// a name it opens by recursion, a frame of a path's length (`PATH_MAX`
/// bytes on Linux, 1 KiB on macOS) for each link, up to 200 of them, even
/// where `SQLITE_OPEN_NOFOLLOW` then refuses it: about 900 KB on Linux for
/// a chain a link at the name may lead into. A smaller stack would let such
/// a chain overflow it and abort the process (a 199-link chain overflowed
/// 128 KiB on macOS). The stack is reserved, not resident: a parked open
/// resolved no link, or it would have been refused, and touched a few
/// pages of it.
const OPEN_STACK: usize = 2 << 20;

/// A connection to the scan `held`, whose path is `path`, as [`connect`]
/// makes one, and `held` back.
///
/// Where the platform names descriptors (macOS's `/dev/fd/N`,
/// [`duscope_walk::descriptor_path`]), `SQLite` opens that name, so that it
/// reads the file just checked whatever the path names now; the name's
/// open is tried again while it cannot open, [`NAME_TRIES`] times at most.
/// A name that fails, or reports another file, refuses the open: `SQLite`
/// is never handed the path there. Where the platform names none (Linux),
/// `SQLite` is handed the path, its directory made canonical
/// ([`sqlite_name`]), with links refused at every component.
///
/// The open runs on a thread of its own, waited for `opening.deadline` at
/// most ([`in_time`]). The thread holds `held` only where `SQLite` opens the
/// descriptor's name, which must stay the file's until the open has
/// returned; where it opens the path, the caller keeps `held`. On Linux a
/// FIFO renamed over the path between the check and `SQLite`'s open, which
/// `SQLite` opens to wait for a writer, fails the open at the deadline; its
/// thread stays parked in `open(2)` until a writer comes or the process
/// ends, holding no descriptor of the process. The process holds at most
/// [`PARKED_OPENS`] such opens (`opening.parked`); past that every open is
/// refused at once, no thread started, until one returns. A regular file
/// renamed over the path there is read under the checks every connection
/// gets, with the checked file's budget, under the ceiling and the heap
/// limit.
fn connect_file(
    path: &Path,
    held: std::fs::File,
    opening: &Opening,
) -> Result<(Connection, std::fs::File), Unopened> {
    let named = if opening.by_name {
        None
    } else {
        (opening.name)(&held).map_err(|e| {
            format!("it could not be opened: the system did not name the file it checked ({e})")
        })?
    };
    // The thread holds the file only while `SQLite` opens its name.
    let (name, most, lent, kept) = match named {
        Some(name) => (name, NAME_TRIES, Some(held), None),
        None => (sqlite_name(path)?, 1, None, Some(held)),
    };
    let (db, lent) = in_time(opening.deadline, opening.parked, move || {
        (tried(most, || connect(&name)), lent)
    })?;
    let db = db.map_err(|e| Unopened::sqlite(&e, open_error(&e)))?;
    match lent.or(kept) {
        Some(held) => Ok((db, held)),
        None => Err("it could not be opened: the open stopped".to_owned().into()),
    }
}

/// [`connect_file`], its refusal's message alone.
#[cfg(test)]
fn connect_held(
    path: &Path,
    held: std::fs::File,
    opening: &Opening,
) -> Result<(Connection, std::fs::File), String> {
    connect_file(path, held, opening).map_err(|refused| refused.message)
}

/// Why a saved scan's file did not open: the message, and where the
/// system refused it, not what the file holds, the kind of the system's
/// error ([`system_refusal`]). A refusal the file's content decides (not a
/// database, a schema no duscope writes, a FIFO or a link at its name) has
/// none.
#[derive(Debug)]
struct Unopened {
    /// What failed, in duscope's words.
    message: String,
    /// The kind of the system's error, where the system refused it.
    system: Option<std::io::ErrorKind>,
}

impl From<String> for Unopened {
    fn from(message: String) -> Unopened {
        Unopened {
            message,
            system: None,
        }
    }
}

impl Unopened {
    /// `SQLite`'s failed open or first read `e`, said as `message`.
    fn sqlite(e: &rusqlite::Error, message: String) -> Unopened {
        Unopened {
            message,
            system: system_refusal(e),
        }
    }

    /// The failed open of the file, `e`, as `message` says it: one with an
    /// error number is the system's (its permissions, the descriptor
    /// limit, a failing disk), but for a file gone from its path, which
    /// reads as a scan no longer there; a refusal of what is at the path,
    /// which [`duscope_walk::open_regular`] makes with none (a link, a
    /// FIFO, a device, a directory), is the file's.
    fn opened(e: &std::io::Error, message: String) -> Unopened {
        let system = e.raw_os_error().is_some() && e.kind() != std::io::ErrorKind::NotFound;
        Unopened {
            message,
            system: system.then(|| e.kind()),
        }
    }

    /// As the error the scan at `file` answers: [`CoreError::IndexUnreadable`]
    /// where the system refused it and a regular file is still at `file`,
    /// `corrupt`'s otherwise. What `SQLite` opens by the name may not be
    /// the file duscope checked: a FIFO or a directory put at the name
    /// fails its reads with an I/O error, which is what is at the name, as
    /// [`duscope_walk::open_regular`] refuses those itself.
    fn error(self, file: &str, corrupt: impl FnOnce(String) -> CoreError) -> CoreError {
        match self.system {
            Some(kind) if regular_at(file) => CoreError::IndexUnreadable {
                file: file.to_owned(),
                message: format!("cannot read the index {file}: {}", self.message),
                kind,
            },
            _ => corrupt(self.message),
        }
    }
}

/// Whether a regular file is at `file` (an lstat, not followed), or what is
/// there cannot be looked at either, which leaves the system's refusal as
/// it is. Nothing at `file`, or anything but a regular file, is no.
fn regular_at(file: &str) -> bool {
    match std::fs::symlink_metadata(file) {
        Ok(found) => found.file_type().is_file(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Where `SQLite`'s error `e`, met as it opened a saved scan or loaded its
/// schema, is the system's refusal and not the file's content: the kind of
/// the system's error. `SQLITE_PERM` is the permissions'
/// (`PermissionDenied`); `SQLITE_CANTOPEN` (but a link refused) and an
/// I/O error (`SQLITE_IOERR_*`: `EIO`, `ESTALE`, a descriptor limit met)
/// another's. A short read, a file shorter than its header says, and
/// memory past the heap limit a crafted file can claim are the file's, as
/// is every other code (`SQLITE_CORRUPT`, `SQLITE_NOTADB`, a schema
/// refused).
fn system_refusal(e: &rusqlite::Error) -> Option<std::io::ErrorKind> {
    use rusqlite::ffi;

    let error = e.sqlite_error()?;
    match error.code {
        rusqlite::ErrorCode::PermissionDenied => Some(std::io::ErrorKind::PermissionDenied),
        rusqlite::ErrorCode::CannotOpen if error.extended_code != ffi::SQLITE_CANTOPEN_SYMLINK => {
            Some(std::io::ErrorKind::Other)
        }
        rusqlite::ErrorCode::SystemIoFailure
            if !matches!(
                error.extended_code,
                ffi::SQLITE_IOERR_SHORT_READ | ffi::SQLITE_IOERR_NOMEM
            ) =>
        {
            Some(std::io::ErrorKind::Other)
        }
        _ => None,
    }
}

/// `open`'s connection, the open tried again while `SQLite` cannot open the
/// name, `most` times at most ([`NAME_TRIES`]).
pub(super) fn tried(
    most: u32,
    open: impl Fn() -> rusqlite::Result<Connection>,
) -> rusqlite::Result<Connection> {
    let mut opens = 1;
    loop {
        match open() {
            Err(e)
                if opens < most
                    && e.sqlite_error_code() == Some(rusqlite::ErrorCode::CannotOpen) =>
            {
                opens += 1;
                std::thread::yield_now();
            }
            db => return db,
        }
    }
}

/// What `open` answers, an open of a saved scan's file by `SQLite` run on a
/// thread of its own, waited for `deadline` at most. Past it the open is
/// given up and stays parked on its thread ([`at_deadline`]); while as many
/// as `parked` holds at most are parked, every open is refused at once, no
/// thread started.
pub(super) fn in_time<T: Send + 'static>(
    deadline: Duration,
    parked: &'static Parked,
    open: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    if parked.opens() >= parked.most {
        return Err(format!(
            "it could not be opened: an earlier open of a saved scan is still waiting, as {} \
             are, the most a process leaves waiting; they end when a writer opens the FIFO \
             each waits on, or the process ends",
            parked.opens()
        ));
    }
    let (sent, received) = mpsc::sync_channel(1);
    // Whether the caller gave the open up at its deadline: the thread then
    // takes itself off `parked` as it returns.
    let abandoned = Arc::new(Mutex::new(false));
    let given_up = Arc::clone(&abandoned);
    std::thread::Builder::new()
        .name("duscope-index-open".to_owned())
        .stack_size(OPEN_STACK)
        .spawn(move || {
            let opened = open();
            let given_up = given_up.lock().unwrap_or_else(PoisonError::into_inner);
            if *given_up {
                // No one receives: the connection, and the file where this
                // thread held it, close here.
                parked.opens.fetch_sub(1, Ordering::SeqCst);
            } else {
                let _ = sent.send(opened);
            }
        })
        .map_err(|e| format!("it could not be opened: {e}"))?;
    match received.recv_timeout(deadline) {
        Ok(opened) => Ok(opened),
        Err(mpsc::RecvTimeoutError::Timeout) => at_deadline(&received, &abandoned, parked)
            .ok_or_else(|| {
                format!(
                    "it could not be opened in time: SQLite's open of it took more than {} s, \
                     as an open of a FIFO put at its path does",
                    deadline.as_secs_f64()
                )
            }),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err("it could not be opened: the open stopped".to_owned())
        }
    }
}

/// What [`in_time`] does once its wait for the open's answer,
/// `received`, has passed the deadline, `abandoned` the flag the open's
/// thread reads as it returns: the answer, where the open has given one
/// since the wait ended, which is kept, the open not counted; else the open
/// is given up, marked so, and counted parked, its thread to take itself
/// off the count as it returns. Under `abandoned`'s lock, which the thread
/// takes before it answers, so an open either answers or counts itself
/// off: the count cannot leak.
fn at_deadline<T>(
    received: &mpsc::Receiver<T>,
    abandoned: &Mutex<bool>,
    parked: &Parked,
) -> Option<T> {
    let mut given_up = abandoned.lock().unwrap_or_else(PoisonError::into_inner);
    if let Ok(answer) = received.try_recv() {
        return Some(answer);
    }
    *given_up = true;
    parked.opens.fetch_add(1, Ordering::SeqCst);
    None
}

/// The name `SQLite` is handed for the scan at `path` where the platform
/// names no descriptor: `path`'s directory made canonical, the real path
/// of every component, with the file's name joined after it. An index
/// directory reached through a link (the index directory itself a link,
/// which `--scan`'s resolution allows, or `$XDG_CACHE_HOME` behind one)
/// then opens, while a link put at the scan's name, or at a component once
/// this has resolved them, is refused (`SQLITE_OPEN_NOFOLLOW`,
/// [`connect`]).
fn sqlite_name(path: &Path) -> Result<PathBuf, String> {
    let file = path
        .file_name()
        .ok_or_else(|| "it is not a saved scan's file: its path names no file".to_owned())?;
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let dir = std::fs::canonicalize(dir).map_err(|e| {
        format!("it could not be opened: its directory could not be resolved ({e})")
    })?;
    Ok(dir.join(file))
}

/// What `SQLite`'s failed open of a scan says, in duscope's words: never
/// the name it was handed, which may be `/dev/fd/N`, nor its URI. A link
/// refused is said as [`duscope_walk::open_regular`] says it.
fn open_error(e: &rusqlite::Error) -> String {
    match e.sqlite_error() {
        Some(error) if error.extended_code == rusqlite::ffi::SQLITE_CANTOPEN_SYMLINK => {
            "it is not a saved scan's file: a symbolic link, not followed".to_owned()
        }
        Some(error) => format!(
            "it could not be opened: {}",
            rusqlite::ffi::code_to_str(error.extended_code)
        ),
        None => "it could not be opened".to_owned(),
    }
}

/// Sets what every index connection runs under before its first statement:
/// defensive, the schema untrusted, views and triggers off, the limits, and
/// the process's heap ([`HEAP_LIMIT`]), which bounds what one seek of a
/// crafted index copies: `SQLite` reads an index cell that overflows its
/// page whole before comparing it, up to the pages the file claims
/// (`sqlite3BtreeIndexMoveto`), one step the budget never sees.
fn harden(db: &Connection) -> rusqlite::Result<()> {
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    db.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, SQL_LENGTH)?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, NAME_LENGTH)?;
    db.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    // A pragma that loads no schema: the schema's first load stays
    // `check_schema`'s, under its own bounds.
    db.pragma_update(None, "hard_heap_limit", HEAP_LIMIT)?;
    Ok(())
}

/// What a read's error `e` says: `SQLite`'s own words, and where it ran out
/// of memory, the limit it ran into ([`HEAP_LIMIT`]).
fn read_error(e: &rusqlite::Error) -> String {
    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::OutOfMemory) {
        format!(
            "a read needed more than the {} MiB of memory a saved scan is read with ({e})",
            HEAP_LIMIT >> 20
        )
    } else {
        e.to_string()
    }
}

/// The steps each statement on an index connection may take: what reading
/// every page the file holds many times over takes ([`PAGE_STEPS`]), so
/// that an honest file never spends it, and one whose b-tree pages point
/// back at one another, which a range read follows for ever, is stopped.
/// The pages are those the file holds on disk, never only those it claims:
/// its page count follows its length and its header, which a file made
/// sparse sets as it likes (one of 84 KB on disk claimed 2^32 pages), so it
/// counts at most [`COMPRESSION`] times the pages its blocks hold. And
/// however many it holds, a statement stops at [`CEILING_STEPS`].
///
/// The progress handler counts the steps of the step call under way, and
/// the trace marks where each call ends (a row, or the run's end), so a
/// call that never returns is stopped once it has taken the budget. A run
/// that returns rows for ever is stopped too: at each row, the steps its
/// call took are added to its run's, kept by statement until the run ends.
/// `SQLite` reports every run's end, done, stopped, reset or finalized
/// (`checkProfileCallback` in `sqlite3Step`, `sqlite3_reset` and
/// `sqlite3_finalize`), so its start needs no trace, which would cost each
/// run a copy of its text. Once a run has spent the budget, every later
/// statement on the connection is stopped at its first count: the file is
/// not one duscope wrote.
#[derive(Debug, Default)]
struct Budget {
    /// The file's pages, as many as it holds ([`Budget::install`]).
    pages: AtomicU64,
    /// The pages it claims: its page count.
    claimed: AtomicU64,
    /// The bytes those pages hold, which a read that keeps every row it
    /// reads takes no more of ([`Kept`]).
    bytes: AtomicU64,
    /// The steps a run may take.
    limit: AtomicU64,
    /// The steps of the step call under way, counted.
    call: AtomicU64,
    /// Whether a run has taken more than the limit.
    spent: AtomicBool,
    /// Whether the file was refused as it opened for holding fewer than
    /// half the pages it claims.
    refused: AtomicBool,
    /// The steps every statement took, counted.
    steps: AtomicU64,
    /// The steps of each run under way that has counted any, by statement.
    runs: Mutex<Vec<(usize, u64)>>,
}

impl Budget {
    /// Sets the limit from the pages the file holds and starts counting
    /// every statement `db` runs from here on. The pages are its page count
    /// (`PRAGMA page_count`), cut to what it holds on disk where that is
    /// less ([`budget_pages`]): the blocks the filesystem counts for it
    /// and, when they fall short, the data it holds, read from `disk`, the
    /// file the open checked (or a test's figures). On Linux, where
    /// `SQLite` opens the path, a file swapped in between is held by what
    /// the checked one holds, and by the ceiling.
    fn install(
        budget: &Arc<Budget>,
        db: &mut Connection,
        disk: &dyn OnDisk,
    ) -> rusqlite::Result<()> {
        let claimed = unsigned(db.query_row("PRAGMA page_count", [], |row| row.get(0))?);
        let size = page_size(db)?;
        let pages = budget_pages(claimed, size, disk).map_err(|refusal| {
            budget.refused.store(true, Ordering::Relaxed);
            layout_error(refusal)
        })?;
        budget.claimed.store(claimed, Ordering::Relaxed);
        budget.pages.store(pages, Ordering::Relaxed);
        budget
            .bytes
            .store(pages.saturating_mul(size), Ordering::Relaxed);
        budget.limit.store(
            pages
                .saturating_mul(PAGE_STEPS)
                .clamp(LEAST_STEPS, CEILING_STEPS),
            Ordering::Relaxed,
        );
        let counting = Arc::clone(budget);
        db.progress_handler(BUDGET_STEPS, Some(move || counting.count()))?;
        let marking = Arc::clone(budget);
        db.trace_v2(
            TraceEventCodes::SQLITE_TRACE_ROW | TraceEventCodes::SQLITE_TRACE_PROFILE,
            Some(move |event: TraceEvent<'_>| marking.mark(&event)),
        )
    }

    /// The progress handler, every [`BUDGET_STEPS`] steps of the statement
    /// under way: whether to stop it.
    fn count(&self) -> bool {
        let steps = u64::from(BUDGET_STEPS.unsigned_abs());
        self.steps.fetch_add(steps, Ordering::Relaxed);
        let call = self.call.fetch_add(steps, Ordering::Relaxed) + steps;
        if call > self.limit.load(Ordering::Relaxed) {
            self.spent.store(true, Ordering::Relaxed);
        }
        self.spent.load(Ordering::Relaxed)
    }

    /// The trace: a row, or a run's end, each of which ends the step call
    /// under way.
    fn mark(&self, event: &TraceEvent<'_>) {
        let call = self.call.swap(0, Ordering::Relaxed);
        match event {
            TraceEvent::Row(stmt) if call > 0 => {
                let id = statement(stmt);
                let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
                let total = if let Some((_, steps)) = runs.iter_mut().find(|(s, _)| *s == id) {
                    *steps = steps.saturating_add(call);
                    *steps
                } else {
                    if runs.len() >= RUNS {
                        runs.remove(0);
                    }
                    runs.push((id, call));
                    call
                };
                if total > self.limit.load(Ordering::Relaxed) {
                    self.spent.store(true, Ordering::Relaxed);
                }
            }
            TraceEvent::Profile(stmt, _) => {
                let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
                if !runs.is_empty() {
                    let id = statement(stmt);
                    runs.retain(|(s, _)| *s != id);
                }
            }
            _ => {}
        }
    }

    /// Whether the file claims pages it does not hold and that told: it was
    /// refused as it opened, or a read stopped at the budget cut to the
    /// pages it holds, below the ceiling. A typed fact, where the message
    /// holds text of the file's.
    fn cut(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
            || (self.spent.load(Ordering::Relaxed)
                && self.limit.load(Ordering::Relaxed) < CEILING_STEPS
                && self.pages.load(Ordering::Relaxed) < self.claimed.load(Ordering::Relaxed))
    }

    /// `message`, a failed read's, or what was spent when the budget
    /// stopped it, and, where the budget and not the file's own page count
    /// was the limit, why: the pages it holds on disk, fewer than it
    /// claims ([`BUDGET_CUT`]), or the ceiling ([`BUDGET_CEILING`]).
    fn explain(&self, message: String) -> String {
        if !self.spent.load(Ordering::Relaxed) {
            return message;
        }
        let limit = self.limit.load(Ordering::Relaxed);
        let pages = self.pages.load(Ordering::Relaxed);
        let claimed = self.claimed.load(Ordering::Relaxed);
        let spent = format!("a read ran past {limit} steps");
        if limit >= CEILING_STEPS {
            format!("{spent}, {BUDGET_CEILING}")
        } else if pages < claimed {
            format!(
                "{spent}, more than a file holding {pages} pages needs: it claims {claimed} pages, \
                 {BUDGET_CUT} {pages}"
            )
        } else {
            format!("{spent}, more than a file holding {pages} pages needs")
        }
    }
}

/// What a refusal says where the budget was cut to the pages a file holds
/// on disk, fewer than it claims: a sparse or planted file
/// ([`Budget::cut`]).
const BUDGET_CUT: &str = "but its blocks on disk and the data it holds give";

/// What a refusal says where the ceiling, the most any read may take, was
/// the limit.
const BUDGET_CEILING: &str = "the most a read may take, whatever the file";

/// What a file holds on disk, which its read budget is drawn from.
pub(crate) trait OnDisk {
    /// The blocks the filesystem counts for it, in 512-byte units
    /// (`st_blocks`): 0 where it counts none, or cannot tell.
    fn blocks(&self) -> u64;

    /// The bytes of data it holds, counted to `enough` at most (a sparse
    /// file's holes count none): `None` where the filesystem cannot tell.
    fn data(&self, enough: u64) -> Option<u64>;
}

impl OnDisk for std::fs::File {
    fn blocks(&self) -> u64 {
        self.metadata().map_or(0, |meta| meta.blocks())
    }

    fn data(&self, enough: u64) -> Option<u64> {
        duscope_walk::data_bytes(self, enough).ok()
    }
}

/// The size of `db`'s pages, its file refused where they are smaller than
/// [`LEAST_PAGE_SIZE`], the size every index is written with: a check
/// every connection to a saved scan makes ([`Budget::install`],
/// [`Index::connect_again`]).
fn page_size(db: &Connection) -> rusqlite::Result<u64> {
    let size = unsigned(db.query_row("PRAGMA page_size", [], |row| row.get(0))?);
    if size < LEAST_PAGE_SIZE {
        return Err(layout_error(format!(
            "its pages are {size} bytes, fewer than the {LEAST_PAGE_SIZE} an index is written \
             with"
        )));
    }
    Ok(size)
}

/// The pages a file that claims `claimed` pages of `size` bytes is read
/// as, from what it holds on `disk`: `claimed`, but no more than
/// [`COMPRESSION`] times the pages its blocks hold, unless the data it
/// holds, asked only then, give more. A sparse file's holes take no blocks
/// and hold no data, so a length it claims without holding earns nothing;
/// an honest file is data from end to end, so a filesystem that has not
/// yet counted its blocks (`OpenZFS`, until the write's transaction group
/// syncs) or that compresses it more than [`COMPRESSION`] times over cuts
/// nothing.
///
/// Where the data, asked, fill less than a [`HELD_SHARE`] of the claim, the
/// file is refused (why, as the error): its blocks fall short too, or they
/// were not asked, so it claims a length it does not hold, and an index
/// cell it overflows into that length would cost each seek its claim in
/// memory. Where the filesystem cannot tell, the answer stays what it was:
/// no blocks counted, or the data unknown (an `lseek` error), `claimed`,
/// under the ceiling and the heap limit; blocks but no data (an APFS file
/// compressed by decmpfs, whose `SEEK_DATA` finds none), the blocks' pages.
/// A filesystem that maps no holes (`NFSv3`) and `OpenZFS` asked of a file
/// it has not synced (`EBUSY`) report the whole file, `claimed`.
fn budget_pages(claimed: u64, size: u64, disk: &dyn OnDisk) -> Result<u64, String> {
    let blocks = disk.blocks();
    if blocks == 0 || size == 0 {
        return Ok(claimed);
    }
    let by_blocks = blocks
        .saturating_mul(512)
        .div_ceil(size)
        .saturating_mul(COMPRESSION);
    if by_blocks >= claimed {
        return Ok(claimed);
    }
    match disk.data(claimed.saturating_mul(size)) {
        None => Ok(claimed),
        Some(0) => Ok(by_blocks),
        Some(bytes) => {
            let by_data = bytes.div_ceil(size);
            if by_data.saturating_mul(HELD_SHARE) < claimed {
                Err(format!(
                    "it claims {claimed} pages of {size} bytes, but the data it holds fill \
                     {by_data}, fewer than half: a scan's file holds every page it claims"
                ))
            } else {
                Ok(claimed.min(by_blocks.max(by_data)))
            }
        }
    }
}

/// Which statement `stmt` is while it lives: where `SQLite` keeps its text,
/// which no two live statements share. A statement freed with a run under
/// way ends that run as it goes, which drops what the run counted, so one
/// made where it was starts from nothing.
fn statement(stmt: &StmtRef<'_>) -> usize {
    match stmt.sql() {
        Cow::Borrowed(sql) => sql.as_ptr().addr(),
        Cow::Owned(_) => 0,
    }
}

/// Loads the schema, the connection's first statement, and refuses one no
/// duscope writes: why, if it does. The schema's cost is bounded while it
/// loads, before its objects are counted: each statement's by
/// [`SQL_LENGTH`], at which the parser stops, and their number by a
/// progress handler that stops the load a little past [`SCHEMA_OBJECTS`]
/// rows ([`SCHEMA_CALLS`]), its calls counted in `calls`.
///
/// Then the tables, in three readings that must agree. What `SQLite` read
/// as a table, each row whose type it compares equal to `table`
/// ([`Object::table`]), is held to its shape, every virtual table refused
/// before anything connects it ([`shape`]). Every row must then be as
/// `SQLite` writes it ([`Object::as_written`]): while the schema loads,
/// `sqlite3CheckObjectName` (sqlite3.c:127872, called from
/// `sqlite3StartTable` 128086, `sqlite3CreateIndex` 130937 and
/// `sqlite3BeginTrigger` 159079) holds each row's type, name and table to
/// the statement it parses, but with `sqlite3_stricmp`, in any case and
/// only up to a NUL, so a row typed `table` and a NUL more is a table to
/// `SQLite` and not to a reading of its text. Held to the bytes, the rows
/// typed `table` are `SQLite`'s tables. And where the schema has no view,
/// `SQLite`'s own list of its tables must be those ([`sqlite_tables`]).
/// Returns each table's shape. The schema's load is the first read of the
/// file: where the system refuses it (`EIO`, `ESTALE`), so says the
/// refusal ([`Unopened`]).
fn schema_of(db: &mut Connection, calls: &Arc<AtomicU32>) -> Result<Vec<Shape>, Unopened> {
    let counted = Arc::clone(calls);
    db.progress_handler(
        STEPS_PER_CALL,
        Some(move || counted.fetch_add(1, Ordering::Relaxed) >= SCHEMA_CALLS),
    )
    .map_err(|e| e.to_string())?;
    let too_large = || format!("its schema has more than {SCHEMA_OBJECTS} objects");
    let refused = |e: &rusqlite::Error| {
        if calls.load(Ordering::Relaxed) >= SCHEMA_CALLS {
            Unopened::from(too_large())
        } else {
            Unopened::sqlite(e, e.to_string())
        }
    };
    let schema = (|| {
        // The schema loads as the first statement is prepared.
        let mut stmt = db.prepare(OBJECTS).map_err(|e| refused(&e))?;
        calls.store(0, Ordering::Relaxed);
        schema_objects(&mut stmt).map_err(|e| refused(&e))
    })();
    db.progress_handler(0, None::<fn() -> bool>)
        .map_err(|e| e.to_string())?;
    let objects = schema?;
    if objects.len() > SCHEMA_OBJECTS {
        return Err(too_large().into());
    }
    let tables = objects
        .iter()
        .filter(|o| o.table)
        .map(|o| shape(db, o.plain_name()?))
        .collect::<Result<Vec<Shape>, String>>()?;
    for object in &objects {
        object.as_written()?;
    }
    if !objects.iter().any(|o| o.kind.as_deref() == Some(b"view")) {
        sqlite_tables(db, &tables)?;
    }
    unlisted(db, &objects, &tables)?;
    Ok(tables)
}

/// [`schema_of`], its refusal's message alone.
#[cfg(test)]
fn check_schema(db: &mut Connection, calls: &Arc<AtomicU32>) -> Result<Vec<Shape>, String> {
    schema_of(db, calls).map_err(|refused| refused.message)
}

/// The statement [`schema_objects`] reads.
const OBJECTS: &str = "SELECT type, name, tbl_name FROM sqlite_schema";

/// A row of `sqlite_schema`, as the file holds it.
#[derive(Debug)]
struct Object {
    /// Whether `SQLite` read it as a table: its type, as
    /// `sqlite3_column_text` gives it to `sqlite3InitCallback`
    /// (sqlite3.c:148526) and `sqlite3_stricmp` compares it, is `table` up
    /// to a NUL, in any case.
    table: bool,
    /// Its type, name and table's name: each the bytes of a text, or
    /// `None` for a value of another type.
    kind: Option<Vec<u8>>,
    name: Option<Vec<u8>>,
    on: Option<Vec<u8>>,
}

impl Object {
    /// Its name, as a table's must be to be read: a text without a NUL.
    fn plain_name(&self) -> Result<&str, String> {
        plain(self.name.as_deref())
            .ok_or_else(|| format!("its schema names an object {}", shown(self.name.as_deref())))
    }

    /// Why the row is not as `SQLite` writes it, if it is not: its type
    /// byte for byte `table`, `index`, `view` or `trigger`, its name and
    /// table's name texts without a NUL, and no statistics table, which
    /// only `ANALYZE` writes and duscope never runs (`sqlite3AnalysisLoad`
    /// reads them at load, sqlite3.c:125780, and the planner follows them).
    fn as_written(&self) -> Result<(), String> {
        if !matches!(
            self.kind.as_deref(),
            Some(b"table" | b"index" | b"view" | b"trigger")
        ) {
            return Err(format!(
                "its schema has an object of type {}",
                shown(self.kind.as_deref())
            ));
        }
        let name = self.plain_name()?;
        let Some(on) = plain(self.on.as_deref()) else {
            return Err(format!(
                "its schema has an object {name} on {}",
                shown(self.on.as_deref())
            ));
        };
        for object in [name, on] {
            if object
                .get(..STATISTICS.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(STATISTICS))
            {
                return Err(format!(
                    "its schema has {object}, which duscope never writes"
                ));
            }
        }
        Ok(())
    }
}

/// The start of the name of every table of statistics `SQLite` reads.
const STATISTICS: &str = "sqlite_stat";

/// `bytes` as a name: UTF-8 without a NUL.
fn plain(bytes: Option<&[u8]>) -> Option<&str> {
    std::str::from_utf8(bytes?)
        .ok()
        .filter(|name| !name.contains('\0'))
}

/// `bytes` as a message shows them, escaped.
fn shown(bytes: Option<&[u8]>) -> String {
    match bytes {
        Some(bytes) => format!("\"{}\"", bytes.escape_ascii()),
        None => "that is not text".to_owned(),
    }
}

/// The schema's objects, as `stmt` ([`OBJECTS`]) reads them, up to one past
/// [`SCHEMA_OBJECTS`].
fn schema_objects(stmt: &mut Statement<'_>) -> rusqlite::Result<Vec<Object>> {
    let text = |value: ValueRef<'_>| match value {
        ValueRef::Text(bytes) => Some(bytes.to_vec()),
        _ => None,
    };
    let mut rows = stmt.query([])?;
    let mut objects = Vec::new();
    while let Some(row) = rows.next()? {
        let kind = row.get_ref(0)?;
        let table = match kind {
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes
                .split(|&b| b == 0)
                .next()
                .is_some_and(|kind| kind.eq_ignore_ascii_case(b"table")),
            _ => false,
        };
        objects.push(Object {
            table,
            kind: text(kind),
            name: text(row.get_ref(1)?),
            on: text(row.get_ref(2)?),
        });
        if objects.len() > SCHEMA_OBJECTS {
            break;
        }
    }
    Ok(objects)
}

/// Why `SQLite`'s own list of the schema's tables, `PRAGMA table_list`,
/// differs from `tables`, if it does: its every table (`table`, not
/// `virtual`, `shadow` or `view`) among them, and as many. The list
/// prepares a read of each table it knows no columns of (sqlite3.c:146612),
/// which connects a virtual table and works out a view, so it is read only
/// once every virtual table is refused, and only from a schema without
/// views, whose working out can take a second for a few hundred.
fn sqlite_tables(db: &Connection, tables: &[Shape]) -> Result<(), String> {
    let mut stmt = db
        .prepare("PRAGMA main.table_list")
        .map_err(|e| e.to_string())?;
    let listed = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
        })
        .and_then(Iterator::collect::<rusqlite::Result<Vec<(String, String)>>>)
        .map_err(|e| e.to_string())?;
    let mut found = 0;
    for (name, kind) in &listed {
        if name == "sqlite_schema" {
            continue;
        }
        if kind != "table" || !tables.iter().any(|t| t.name.eq_ignore_ascii_case(name)) {
            return Err(format!(
                "SQLite reads a {kind} {name} its schema does not list as a table"
            ));
        }
        found += 1;
    }
    if found != tables.len() {
        return Err(format!(
            "its schema lists {} tables, SQLite reads {found}",
            tables.len()
        ));
    }
    Ok(())
}

/// A table as `SQLite` reads its statement: its columns, as `PRAGMA
/// table_xinfo` lists them, and whether its primary key is an index of its
/// own (`PRAGMA index_list`'s origin `pk`), as every key but the rowid is.
#[derive(Debug)]
struct Shape {
    name: String,
    columns: Vec<Column>,
    keyed: bool,
}

/// A column as `PRAGMA table_xinfo` reads it.
#[derive(Debug)]
struct Column {
    name: String,
    declared: String,
    not_null: bool,
    default: Option<String>,
    /// Its place in the primary key, from 1; 0 when it is not in it.
    key: i64,
    /// 2 or 3 for a generated column, 1 for a virtual table's hidden one.
    hidden: i64,
}

/// The shape of table `name` of the connection's schema, read without
/// connecting a virtual table: both pragmas are prepared with
/// `SQLITE_PREPARE_NO_VTAB`, under which `sqlite3LocateTable` takes a
/// virtual table for none and fails "no such table", where without it
/// `PRAGMA table_xinfo` would connect the table to list its columns
/// (`sqlite3ViewGetColumnNames`). A table name without the flag finds
/// nothing and fails no statement, so the failure is a virtual table's.
fn shape(db: &Connection, name: &str) -> Result<Shape, String> {
    let columns = columns(db, name)?;
    if columns.is_empty() {
        return Err(format!(
            "its schema lists a table {name} that SQLite does not read as one"
        ));
    }
    let mut stmt = pragma(db, name, "index_list")?;
    let origins = stmt
        .query_map([], |row| row.get::<_, String>(3))
        .and_then(Iterator::collect::<rusqlite::Result<Vec<String>>>)
        .map_err(|e| e.to_string())?;
    Ok(Shape {
        name: name.to_owned(),
        columns,
        keyed: origins.iter().any(|origin| origin == "pk"),
    })
}

/// The columns of table `name` as `PRAGMA table_xinfo` lists them, read
/// without connecting a virtual table ([`shape`]): none where `SQLite` has
/// no table of that name.
fn columns(db: &Connection, name: &str) -> Result<Vec<Column>, String> {
    let mut stmt = pragma(db, name, "table_xinfo")?;
    stmt.query_map([], |row| {
        Ok(Column {
            name: row.get(1)?,
            declared: row.get(2)?,
            not_null: row.get::<_, i64>(3)? != 0,
            default: row.get(4)?,
            key: row.get(5)?,
            hidden: row.get(6)?,
        })
    })
    .and_then(Iterator::collect::<rusqlite::Result<Vec<Column>>>)
    .map_err(|e| e.to_string())
}

/// `PRAGMA main.<pragma>('<name>')`, prepared with
/// `SQLITE_PREPARE_NO_VTAB` ([`shape`]).
fn pragma<'db>(db: &'db Connection, name: &str, pragma: &str) -> Result<Statement<'db>, String> {
    let quoted = name.replace('\'', "''");
    db.prepare_with_flags(
        &format!("PRAGMA main.{pragma}('{quoted}')"),
        PrepFlags::SQLITE_PREPARE_NO_VTAB,
    )
    .map_err(|e| {
        if e.to_string().starts_with("no such table") {
            format!("its schema has a virtual table, {name}")
        } else {
            e.to_string()
        }
    })
}

/// Why a table of [`SCHEMA`]'s that the rows do not list as a table is one
/// to `SQLite`, if it is: never, where the readings agree
/// ([`check_schema`]), so that every table of the layout `SQLite` has is
/// held to it ([`held_to_layout`]). A view of its name is not a table: a
/// read of it fails ("access to view prohibited").
fn unlisted(db: &Connection, objects: &[Object], tables: &[Shape]) -> Result<(), String> {
    for written in written_shapes()? {
        let name = &written.name;
        let view = objects.iter().any(|o| {
            o.kind.as_deref() == Some(b"view")
                && plain(o.name.as_deref()).is_some_and(|n| n.eq_ignore_ascii_case(name))
        });
        if view || tables.iter().any(|t| t.name.eq_ignore_ascii_case(name)) {
            continue;
        }
        if !columns(db, name)?.is_empty() {
            return Err(format!(
                "SQLite reads a table {name} its schema does not list as one"
            ));
        }
    }
    Ok(())
}

/// The tables of [`SCHEMA`] as `SQLite` reads them, read once.
fn written_shapes() -> Result<&'static [Shape], String> {
    static WRITTEN: OnceLock<Result<Vec<Shape>, String>> = OnceLock::new();
    WRITTEN
        .get_or_init(|| {
            let db = Connection::open_in_memory().map_err(|e| e.to_string())?;
            db.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
            let mut stmt = db.prepare(OBJECTS).map_err(|e| e.to_string())?;
            let objects = schema_objects(&mut stmt).map_err(|e| e.to_string())?;
            objects
                .iter()
                .filter(|o| o.table)
                .map(|o| shape(&db, o.plain_name()?))
                .collect()
        })
        .as_deref()
        .map_err(Clone::clone)
}

/// The file's `index_version`, read once `scan_meta`'s `key` and `value`,
/// which hold it in every major, are found to be plain columns: the rest
/// of the layout may be another major's.
fn index_version(db: &Connection, found: &[Shape]) -> Result<String, String> {
    let meta = found
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case("scan_meta"));
    for c in meta.iter().flat_map(|t| &t.columns) {
        if c.hidden != 0
            && (c.name.eq_ignore_ascii_case("key") || c.name.eq_ignore_ascii_case("value"))
        {
            return Err(format!("scan_meta.{} is a generated column", c.name));
        }
    }
    // Any value is a version: one that is not text, or not `major.minor`,
    // is of no major this build reads ([`major`]), and refused so, never
    // as a damaged file.
    db.query_row(
        "SELECT value FROM scan_meta WHERE key = 'index_version'",
        [],
        |row| {
            Ok(match row.get_ref(0)? {
                ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
                ValueRef::Integer(n) => format!("{n} (stored as an integer, not as text)"),
                ValueRef::Real(x) => format!("{x} (stored as a real, not as text)"),
                ValueRef::Blob(_) => "a blob, not text".to_owned(),
                ValueRef::Null => "NULL, not text".to_owned(),
            })
        },
    )
    .map_err(|e| e.to_string())
}

/// Holds each table of `found` that [`SCHEMA`] has to the shape the writer
/// gives it: why not, if one departs from it. Each column of the writer's
/// is there as it declares it, never generated, but for one the format
/// added within 3.0 ([`ADDED_WITHIN_3_0`]), which an older 3.0 file lacks; `id`,
/// where it is the key, is the rowid (`INTEGER PRIMARY KEY`, so no key
/// index of its own); an added column is plain and nullable, as the
/// format's minor rule allows. A table `SQLite` does not have
/// ([`unlisted`]) is no departure: reading it fails.
fn held_to_layout(found: &[Shape]) -> Result<(), String> {
    for written in written_shapes()? {
        let Some(table) = found
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(&written.name))
        else {
            continue;
        };
        departure(table, written)?;
    }
    Ok(())
}

/// Why `table` departs from `written`, its shape as the writer declares it.
/// A column of [`ADDED_WITHIN_3_0`] may be missing.
fn departure(table: &Shape, written: &Shape) -> Result<(), String> {
    let t = &written.name;
    let column = |name: &str| {
        table
            .columns
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    };
    if !written.keyed
        && let Some(id) = written.columns.iter().find(|c| c.key == 1)
    {
        let rowid = column(&id.name).is_some_and(|c| {
            c.key == 1 && c.hidden == 0 && c.declared.eq_ignore_ascii_case(&id.declared)
        });
        if table.keyed || !rowid {
            return Err(format!("{t}.{} is not its INTEGER PRIMARY KEY", id.name));
        }
    }
    for w in &written.columns {
        let Some(c) = column(&w.name) else {
            if added_within_3_0(t, &w.name) {
                continue;
            }
            return Err(format!("{t} has no column {}", w.name));
        };
        if c.hidden != 0 {
            return Err(format!("{t}.{} is a generated column", w.name));
        }
        if !c.declared.eq_ignore_ascii_case(&w.declared) {
            return Err(format!(
                "{t}.{} is declared {}, not {}",
                w.name, c.declared, w.declared
            ));
        }
        // A column the format lets hold NULL may be declared NOT NULL, as
        // the 3.0 files written before `dirs.ctime`, `files.ctime` and
        // `files.nlink` took NULL declare them: its values are a part of
        // those the reader takes.
        let stricter = c.not_null && !w.not_null;
        if (c.not_null != w.not_null && !stricter) || c.default != w.default || c.key != w.key {
            return Err(format!(
                "{t}.{} is not declared as the index format declares it",
                w.name
            ));
        }
    }
    for c in &table.columns {
        let added = !written
            .columns
            .iter()
            .any(|w| w.name.eq_ignore_ascii_case(&c.name));
        if added && (c.hidden != 0 || c.not_null || c.default.is_some() || c.key != 0) {
            return Err(format!("{t}.{} is not a plain nullable column", c.name));
        }
    }
    Ok(())
}

/// Whether `table.column` is one of [`ADDED_WITHIN_3_0`].
fn added_within_3_0(table: &str, column: &str) -> bool {
    ADDED_WITHIN_3_0
        .iter()
        .any(|&(t, c)| t.eq_ignore_ascii_case(table) && c.eq_ignore_ascii_case(column))
}

/// The columns of [`ADDED_WITHIN_3_0`] that the tables `found` lack.
fn absent_columns(found: &[Shape]) -> Vec<(&'static str, &'static str)> {
    ADDED_WITHIN_3_0
        .into_iter()
        .filter(|&(table, column)| {
            !found.iter().any(|t| {
                t.name.eq_ignore_ascii_case(table)
                    && t.columns
                        .iter()
                        .any(|c| c.name.eq_ignore_ascii_case(column))
            })
        })
        .collect()
}

/// The subdirectories of a directory (`?1`) through `dirs_parent_name`:
/// each one's id and last id. Only rows after it: a row that names itself
/// its parent would be its own subdirectory.
const CHILD_DIRS: &str = "SELECT id, last_id FROM dirs INDEXED BY dirs_parent_name \
                          WHERE parent_id = ?1 AND id > ?1 ORDER BY id";

/// Whether the subtrees `dirs` (each one's first and last id) fill the ids
/// from `files_end + 1` to `last` in order, with no gap and no overlap, as
/// `query::fills` holds a walk of a saved scan to them.
fn fills(dirs: &[(u32, u32)], files_end: u32, last: u32) -> bool {
    let mut next = u64::from(files_end) + 1;
    for &(first, end) in dirs {
        if u64::from(first) != next || end < first {
            return false;
        }
        next = u64::from(end) + 1;
    }
    next == u64::from(last) + 1
}

/// How `SQLite` plans [`CHILD_DIRS`] on a `dirs_parent_name` a search reads,
/// in lower case: a search of `dirs` through it (covering or not) whose
/// first condition is `parent_id`'s, any other (`rowid>?`) narrowing it.
const PARENT_SEARCH: [&str; 2] = ["search dirs using ", "index dirs_parent_name (parent_id=?"];

/// Whether the file's schema, already checked, has a `dirs_parent_name`
/// that finds a directory's subdirectories by a search ([`Index::child_dirs`],
/// [`Index::lookup`]), as `SQLite` plans [`CHILD_DIRS`] ([`PARENT_SEARCH`]):
/// not one it would read whole for each directory, as it would one whose
/// first key is not `parent_id`, an expression, or `parent_id` in a
/// collation of its own (which no pragma shows of the table's column), and
/// not a partial one, which `INDEXED BY` refuses. A walk down the tree
/// through such an index would read `dirs` once for each directory.
fn has_parent_index(db: &Connection) -> rusqlite::Result<bool> {
    let mut plan = match db.prepare(&format!("EXPLAIN QUERY PLAN {CHILD_DIRS}")) {
        Ok(plan) => plan,
        Err(e) if e.to_string().starts_with("no such index") => return Ok(false),
        Err(e) if e.to_string().starts_with("no query solution") => return Ok(false),
        Err(e) => return Err(e),
    };
    let first = plan
        .query_map([0], |row| row.get::<_, String>(3))?
        .next()
        .transpose()?;
    Ok(first.is_some_and(|plan| {
        let plan = plan.to_ascii_lowercase();
        let [search, through] = PARENT_SEARCH;
        plan.starts_with(search) && plan.contains(through)
    }))
}

/// Whether the file's schema, already checked, has a size index the queries
/// can name ([`Index::size_index`]), read from `SQLite`'s own description of
/// it rather than its statement: `files_allocated` among the indexes of
/// `files` (names in any case, as `SQLite` matches them), not partial, which
/// `INDEXED BY` refuses for a query its condition does not cover, and not
/// unique, which the planner would trust to hold one file of each size;
/// its first key the column `allocated`, not an expression.
fn has_size_index(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT count(*) FROM pragma_index_list('files') AS l, \
         pragma_index_xinfo('files_allocated') AS x \
         WHERE l.name = 'files_allocated' COLLATE NOCASE AND l.partial = 0 \
         AND l.\"unique\" = 0 AND x.seqno = 0 AND x.name = 'allocated' COLLATE NOCASE",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|n| n > 0)
}

/// `scan_meta`'s rows, by key: at most [`META_ROWS`], their keys and values
/// at most [`META_BYTES`], each value [`VALUE_LENGTH`], the longest the
/// connection reads, only while they are read. Past either, why not.
fn meta_keys(db: &Connection) -> Result<HashMap<String, Value>, String> {
    let read = || -> rusqlite::Result<Result<HashMap<String, Value>, String>> {
        let mut stmt = db.prepare("SELECT key, value FROM scan_meta")?;
        let mut rows = stmt.query([])?;
        let mut keys = HashMap::new();
        let (mut n, mut bytes) = (0, 0usize);
        while let Some(row) = rows.next()? {
            n += 1;
            if n > META_ROWS {
                return Ok(Err(format!("scan_meta has more than {META_ROWS} rows")));
            }
            let size = |value: ValueRef<'_>| match value {
                ValueRef::Text(b) | ValueRef::Blob(b) => b.len(),
                _ => 8,
            };
            bytes = bytes
                .saturating_add(size(row.get_ref(0)?))
                .saturating_add(size(row.get_ref(1)?));
            if bytes > META_BYTES {
                return Ok(Err(format!("scan_meta holds more than {META_BYTES} bytes")));
            }
            keys.insert(row.get::<_, String>(0)?, row.get::<_, Value>(1)?);
        }
        Ok(Ok(keys))
    };
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, VALUE_LENGTH)
        .map_err(|e| e.to_string())?;
    let keys = read();
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, NAME_LENGTH)
        .map_err(|e| e.to_string())?;
    keys.map_err(|e| e.to_string())?
}

/// Whether `text` is a version as duscope writes `tool_version`:
/// `major.minor.patch`, perhaps with a pre-release or build suffix.
fn is_version(text: &str) -> bool {
    let core = text.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `version`, a file's `index_version`, is of an older major than
/// the one this build reads: a file an earlier release wrote, which no
/// lookup reads and `scans --prune` removes. A newer major, or a version
/// that is not `major.minor`, is not older.
pub fn older_major(version: &str) -> bool {
    major(version).is_some_and(|major| major < MAJOR)
}

/// The major of a `major.minor` version, each part ASCII digits alone: a
/// sign, a space or a third part makes no version.
fn major(version: &str) -> Option<u32> {
    let (major, minor) = version.split_once('.')?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(major) || !digits(minor) {
        return None;
    }
    minor.parse::<u32>().ok()?;
    major.parse().ok()
}

/// An unsigned value from the index's signed integer with the same bits.
#[allow(clippy::cast_sign_loss)]
fn unsigned(value: i64) -> u64 {
    value as u64
}

/// `scan_meta`'s values, by key, read leniently: a missing key or a value
/// of another type reads as empty.
struct Meta<'a>(&'a HashMap<String, Value>);

impl Meta<'_> {
    fn int(&self, key: &str) -> i64 {
        self.opt_int(key).unwrap_or(0)
    }

    fn opt_int(&self, key: &str) -> Option<i64> {
        match self.0.get(key) {
            Some(Value::Integer(n)) => Some(*n),
            Some(Value::Text(t)) => t.parse().ok(),
            _ => None,
        }
    }

    fn text(&self, key: &str) -> String {
        self.opt_text(key).unwrap_or_default()
    }

    /// `size_measure`: the one size the tree's source held, or `None`
    /// where it held both (or the file predates the key).
    fn size_measure(&self) -> Option<&'static str> {
        match self.opt_text("size_measure").as_deref() {
            Some("apparent") => Some("apparent"),
            Some("allocated") => Some("allocated"),
            _ => None,
        }
    }

    fn opt_text(&self, key: &str) -> Option<String> {
        match self.0.get(key) {
            Some(Value::Text(t)) => Some(t.clone()),
            Some(Value::Integer(n)) => Some(n.to_string()),
            Some(Value::Blob(b)) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        }
    }

    fn bytes(&self, key: &str) -> Vec<u8> {
        match self.0.get(key) {
            Some(Value::Blob(b)) => b.clone(),
            Some(Value::Text(t)) => t.as_bytes().to_vec(),
            _ => Vec::new(),
        }
    }
}

pub(crate) mod range;

#[cfg(test)]
pub(crate) mod tests;
