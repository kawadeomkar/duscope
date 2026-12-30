//! Import: a tree another tool wrote, read into an [`Arena`] as a walk
//! delivers one, for the roll-up and the index writer: ncdu's JSON export,
//! gdu's (ncdu's format, but with a directory's cumulative sizes), and
//! GrandPerspective's `.gpscan` (format 7).
//!
//! - **Streaming:** the file is read once, front to back. Memory holds the
//!   arena, and for each open directory its place and 8 bytes for each of
//!   its entries so far, never the file. A directory's names are checked
//!   for one that comes twice at its close, sorted. A string of ncdu's and
//!   gdu's JSON is held to 4 KiB and one character; a `.gpscan`'s reader
//!   holds the XML event it reads, at most 2 MiB, and the name of each
//!   element open, at most 256 bytes, the elements it passes over at most
//!   4,096 deep.
//! - **Gzip** is recognised by its magic bytes, whatever the format, and
//!   read through a cap of [`DECOMPRESSED_CAP`] bytes of decompressed data.
//!   The cap also bounds the tree a gzipped file may hold, in proportion:
//!   at most [`ENTRIES_MAX`] entries, one for each [`ENTRY_BYTES`] bytes of
//!   the cap, and no directory more than [`DEPTH_MAX`] levels below the
//!   root, one for each [`LEVEL_BYTES`]; past either the file is refused as
//!   it is read. A regular file not gzipped is read whole, its size the
//!   only bound; anything else not gzipped, a pipe above all, has no size,
//!   and is read through the same cap and held to the same limits
//!   ([`Origin`]).
//! - **The format** is the one asked for, or else told from the file: XML
//!   is a `.gpscan`; JSON is gdu's when its `progname` is `gdu`, else
//!   ncdu's.
//! - **Directory sizes:** ncdu's are each directory's own; gdu's include
//!   everything under it, so a gdu directory's own sizes are taken as 0 and
//!   the roll-up adds the totals up from the entries; a `.gpscan` gives no
//!   folder sizes.
//! - **What the formats do not hold** is not made up: an import is a basic
//!   scan (no access or creation times), and holds the owners and modes
//!   only where the file gives them (ncdu's `-e`); no format holds a change
//!   time, so an import has none ([`CTIME_UNKNOWN`]); a hard link whose
//!   file gives no link count has none ([`NLINK_UNKNOWN`]); a file that
//!   leaves out an entry's modification time (ncdu's export without `-e`,
//!   a `.gpscan` element without `modified`) makes the arena say so
//!   ([`Arena::times_absent`]), the time reading 0; a `.gpscan`'s one size,
//!   in the measure it names, stands for both ([`Imported::size_measure`]),
//!   and a count of files (its tally) is refused. An unreadable
//!   directory's error is `EACCES`, as the formats do not say which; a
//!   hard link without an inode number is a file of one link.
//! - **Names** must be names: not empty, not `.` or `..`, without `/` or a
//!   NUL byte, at most 1 KiB, and unique in their directory. The root is
//!   the path the file gives the tree, at most 4 KiB as the file gives it
//!   and as it is saved, absolute ([`check_root`]). Both are the limits
//!   the index reader holds a saved scan's rows to, so that an import
//!   saves no scan it would refuse to read; the file is refused as it is
//!   read, before anything is saved.
//! - **Sizes** may add up to 8 EiB (`i64::MAX` bytes), as the index's
//!   columns hold.

// GrandPerspective is a name, not code.
#![allow(clippy::doc_markdown)]

mod gpscan;
mod ncdu;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read};
use std::mem::size_of;

use duscope_walk::{
    Attrs, Boundary, DirId, Entry, Flags, FullAttrs, Kind, NameRef, ScanError, ScanEvent, Share,
    Skip,
};
use flate2::read::MultiGzDecoder;

use crate::CoreError;
use crate::arena::{Arena, CTIME_UNKNOWN, EntryIdx, NLINK_UNKNOWN};
use crate::index::reader::{NAME_BYTES, NAME_LENGTH};

/// The most decompressed data a gzipped file may hold: 1 GiB.
pub const DECOMPRESSED_CAP: u64 = 1 << 30;

/// Bytes of the cap for each entry a gzipped file's tree may hold: 128.
/// An entry takes 13 bytes of a file at the least (`,{"name":"a"}`), and
/// the import holds 40 to 300 bytes for each until the scan is saved, by
/// its shape, with glibc's allocator (up to about 420 with mimalloc, as the
/// Linux archives allocate, where the index's sort runs in memory), and its
/// name besides, and 28 more where the file gives owners and modes (ncdu's
/// `-e`, kept as a scan with `--attrs full` keeps them); so the cap alone let a file hold 80 million entries, which
/// could cost 20 GiB. One for each 128 bytes holds
/// it to 8,388,608, eight times the largest bench tree (a million
/// entries). ncdu's exports take 53 to 60 bytes an entry, so a real one
/// meets this limit at 450 to 500 MB decompressed; a larger tree imports
/// from the file decompressed, which has no such limit. A pipe is held to
/// the same cap and limits, gzipped or not.
pub const ENTRY_BYTES: u64 = 128;

/// Bytes of the cap for each level of directories a gzipped file's tree
/// may nest: 256 KiB. The deepest path a tool that opens directories by
/// their paths can name is 2,048 levels on Linux (`PATH_MAX`, 4,096
/// bytes, of one-byte names) and 512 on macOS; the real trees measured
/// were at most 12 deep.
pub const LEVEL_BYTES: u64 = 1 << 18;

/// The most entries a gzipped file's tree may hold, the root, every
/// directory and file, and every entry the tool could not read included:
/// 8,388,608.
pub const ENTRIES_MAX: u64 = DECOMPRESSED_CAP / ENTRY_BYTES;

/// The most levels below the root a gzipped file's directories may nest,
/// as the index's `depth` counts them (the root 0): 4,096.
pub const DEPTH_MAX: u64 = DECOMPRESSED_CAP / LEVEL_BYTES;

/// The deepest an element the readers pass over may nest, whatever the
/// file: 4,096.
const SKIP_DEPTH_MAX: usize = 1 << 12;

/// The end of every refusal for a limit of a gzipped file or a pipe (the
/// cap, the entries, the depth): the way past it, for a tree that large.
const PAST_LIMITS: &str = "a file not gzipped has no such limit";

/// Whether `why`, the message of a [`CoreError::ImportInvalid`], refuses
/// an input for a limit of a gzipped file or a pipe (the cap, the entries
/// or the depth), which a regular file not gzipped is not held to: a
/// refusal a file lifts, unlike one of a file that is not a tree. Each such
/// refusal ends with the same words, and no other does; the message stays
/// one string, which the fuzz targets and the tests read.
pub fn past_limits(why: &str) -> bool {
    why.ends_with(PAST_LIMITS)
}

/// What an import's input is, which decides what bounds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A regular file: one not gzipped is read whole, its size the bound
    /// of the tree it can describe.
    File,
    /// Anything else, a pipe above all (`gzip -dc FILE | duscope import -`):
    /// it has no size, so it is read through [`DECOMPRESSED_CAP`] and held
    /// to the limits a gzipped file is, gzipped or not.
    Stream,
}

/// What the limits hold, as their refusals name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// A gzipped file or stream, through the cap of its decompressed data.
    Gzip,
    /// A stream not gzipped, through the cap of what is read from it.
    Pipe,
}

impl Held {
    /// The input, as a refusal names it.
    fn what(self) -> &'static str {
        match self {
            Held::Gzip => "a gzipped file",
            Held::Pipe => "a pipe",
        }
    }

    /// Where the cap's bytes come from, as a refusal says it.
    fn whence(self) -> &'static str {
        match self {
            Held::Gzip => "it may decompress to",
            Held::Pipe => "read from it",
        }
    }
}

/// What an import may hold: the cap a gzipped file or a pipe is read
/// through, and the tree it implies; or no limit, for a regular file not
/// gzipped.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    cap: u64,
    entries: u64,
    depth: u64,
    of: Held,
}

impl Limits {
    /// The limits of `of` read through `cap` bytes.
    fn of(cap: u64, of: Held) -> Limits {
        Limits {
            cap,
            entries: cap / ENTRY_BYTES,
            depth: cap / LEVEL_BYTES,
            of,
        }
    }

    /// No limit: a regular file not gzipped, read whole. (`of` is never
    /// named: nothing passes a limit of `u64::MAX`.)
    const NONE: Limits = Limits {
        cap: u64::MAX,
        entries: u64::MAX,
        depth: u64::MAX,
        of: Held::Gzip,
    };
}

/// The error number of a directory the tool could not read.
const EACCES: i32 = 13;

/// The longest root path an import saves, in bytes: the whole path, as
/// the root's row of the index holds it (absolute, a relative one joined
/// to the working directory), which the reader reads under its longest
/// string or BLOB, [`NAME_LENGTH`] (`SQLITE_LIMIT_LENGTH`, which counts a
/// BLOB's bytes). Every other name is held to [`NAME_BYTES`], as the
/// reader holds it.
const ROOT_BYTES: usize = NAME_LENGTH.unsigned_abs() as usize;

/// The tool that wrote a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFormat {
    /// ncdu's JSON export.
    Ncdu,
    /// gdu's JSON export.
    Gdu,
    /// GrandPerspective's scan dump.
    Gpscan,
}

impl ImportFormat {
    /// The format's name, as `--format` spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            ImportFormat::Ncdu => "ncdu",
            ImportFormat::Gdu => "gdu",
            ImportFormat::Gpscan => "gpscan",
        }
    }

    /// `scan_meta.source` for an index imported from it.
    pub fn source(self) -> &'static str {
        match self {
            ImportFormat::Ncdu => "import:ncdu",
            ImportFormat::Gdu => "import:gdu",
            ImportFormat::Gpscan => "import:gpscan",
        }
    }
}

/// A tree read from a file.
#[derive(Debug)]
pub struct Imported {
    /// The tree, as a walk would have delivered it; not yet rolled up.
    pub arena: Arena,
    /// The format it was read as.
    pub format: ImportFormat,
    /// The root's path, as the file gives it.
    pub root: Vec<u8>,
    /// When the tool read the tree, Unix nanoseconds, where the file says.
    pub scanned_at: Option<i64>,
    /// Directories the tool could not read.
    pub unreadable_dirs: u64,
    /// Entries the tool could not read.
    pub entry_errors: u64,
    /// Directories the tool listed but did not enter.
    pub skipped_dirs: u64,
    /// Entries an exclude pattern left out, and directories it kept the
    /// tool out of.
    pub excluded: u64,
    /// Directories the tool did not enter because they are other volumes.
    pub mounts_excluded: u64,
    /// The one size the file held, which both of an entry's sizes hold: a
    /// `.gpscan`'s, in the measure its `fileSizeMeasure` names; `None` where
    /// the file holds both (ncdu's, gdu's).
    pub size_measure: Option<SizeMeasure>,
}

/// The one size a `.gpscan` holds for each file, as its `fileSizeMeasure`
/// names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeMeasure {
    /// `logical`: the file's length, its apparent size.
    Apparent,
    /// `physical`: the bytes it takes on disk, its allocated size.
    Allocated,
}

impl SizeMeasure {
    /// Its name in `scan_meta.size_measure` and `size_kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            SizeMeasure::Apparent => "apparent",
            SizeMeasure::Allocated => "allocated",
        }
    }
}

/// Reads the tree in `input`, the bytes of a regular file, as `format` or
/// the format the file shows: [`import_from`] with [`Origin::File`].
///
/// # Errors
///
/// As [`import_from`].
pub fn import(input: impl Read, format: Option<ImportFormat>) -> Result<Imported, CoreError> {
    import_from(input, format, Origin::File)
}

/// Reads the tree in `input`, as `format` or the format the file shows. A
/// gzipped input, and any input from a [`Origin::Stream`], is read through
/// [`DECOMPRESSED_CAP`] and its tree held to the limits it implies; a
/// regular file not gzipped is read whole.
///
/// # Errors
///
/// [`CoreError::ImportInvalid`] for a file that is not what its format
/// says, or that is gzipped or a stream and passes [`DECOMPRESSED_CAP`] or
/// holds more than [`ENTRIES_MAX`] entries or a directory more than
/// [`DEPTH_MAX`] levels down; [`CoreError::ImportRead`] when `input` cannot
/// be read.
pub fn import_from(
    input: impl Read,
    format: Option<ImportFormat>,
    origin: Origin,
) -> Result<Imported, CoreError> {
    import_within(input, format, DECOMPRESSED_CAP, origin)
}

/// [`import`], with the decompressed data capped at `cap` bytes, and a
/// gzipped file's tree held to the limits `cap` implies.
#[cfg(test)]
fn import_capped(
    input: impl Read,
    format: Option<ImportFormat>,
    cap: u64,
) -> Result<Imported, CoreError> {
    import_within(input, format, cap, Origin::File)
}

/// [`import_from`], through a cap of `cap` bytes and the limits it implies.
fn import_within(
    input: impl Read,
    format: Option<ImportFormat>,
    cap: u64,
    origin: Origin,
) -> Result<Imported, CoreError> {
    let (head, rest) = peel(input, 2)?;
    let gzip = head.starts_with(&[0x1f, 0x8b]);
    let input = io::Cursor::new(head).chain(rest);
    if gzip {
        // From a stream, the bytes read are held to the cap as well as the
        // bytes decompressed: deflate's empty blocks, or empty gzip
        // members, decompress to nothing, and would be read for ever. A
        // regular file's size bounds them.
        let input: Box<dyn Read + '_> = if origin == Origin::Stream {
            Box::new(Capped {
                inner: input,
                cap,
                left: cap,
                of: Held::Pipe,
            })
        } else {
            Box::new(input)
        };
        let capped = Capped {
            inner: MultiGzDecoder::new(input),
            cap,
            left: cap,
            of: Held::Gzip,
        };
        read(Box::new(capped), format, Limits::of(cap, Held::Gzip))
    } else if origin == Origin::Stream {
        let capped = Capped {
            inner: input,
            cap,
            left: cap,
            of: Held::Pipe,
        };
        read(Box::new(capped), format, Limits::of(cap, Held::Pipe))
    } else {
        read(Box::new(input), format, Limits::NONE)
    }
}

/// Reads the tree in the (decompressed) `input`, through one reader type,
/// so that each format's reader is compiled once.
fn read(
    input: Box<dyn Read + '_>,
    format: Option<ImportFormat>,
    limits: Limits,
) -> Result<Imported, CoreError> {
    // A byte-order mark before the first character, whatever the format.
    let (mut head, rest) = peel(input, 3)?;
    if head.starts_with(b"\xef\xbb\xbf") {
        head.clear();
    }
    let mut input = BufReader::new(io::Cursor::new(head).chain(rest));
    let format = match format {
        Some(format) => Some(format),
        None => sniff(&mut input)?,
    };
    let tree = Builder::new(limits);
    match format {
        Some(ImportFormat::Gpscan) => gpscan::read(&mut input, tree),
        format => ncdu::read(&mut input, format, tree),
    }
}

/// The first `n` bytes of `input` (fewer only at its end), however short
/// its reads, and the rest of it.
fn peel<R: Read>(mut input: R, n: u64) -> Result<(Vec<u8>, R), CoreError> {
    let mut head = Vec::new();
    (&mut input)
        .take(n)
        .read_to_end(&mut head)
        .map_err(|e| read_error(&e))?;
    Ok((head, input))
}

/// The format the file's first character shows: `<` for XML, a
/// `.gpscan`; `None` for JSON, whose metadata tells ncdu's from gdu's.
fn sniff(input: &mut dyn BufRead) -> Result<Option<ImportFormat>, CoreError> {
    loop {
        let buf = input.fill_buf().map_err(|e| read_error(&e))?;
        let Some(&first) = buf.first() else {
            return Err(CoreError::ImportInvalid("the file is empty".to_owned()));
        };
        if first.is_ascii_whitespace() {
            input.consume(1);
            continue;
        }
        return match first {
            b'<' => Ok(Some(ImportFormat::Gpscan)),
            b'[' => Ok(None),
            _ => Err(CoreError::ImportInvalid(
                "the file is neither JSON (ncdu, gdu) nor XML (a .gpscan)".to_owned(),
            )),
        };
    }
}

/// An error reading the file: the cap, a damaged or cut-off gzip stream,
/// or the file itself.
fn read_error(error: &io::Error) -> CoreError {
    let cap = error
        .get_ref()
        .and_then(<dyn std::error::Error + Send + Sync>::downcast_ref::<CapPassed>);
    if let Some(&CapPassed(cap, of)) = cap {
        return CoreError::ImportInvalid(match of {
            Held::Gzip => format!(
                "the file decompresses to more than {cap} bytes, the import's cap; {PAST_LIMITS}"
            ),
            Held::Pipe => format!(
                "the pipe gives more than {cap} bytes, the most an import reads from one; {PAST_LIMITS}"
            ),
        });
    }
    match error.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => {
            CoreError::ImportInvalid(format!("the gzip stream is damaged: {error}"))
        }
        io::ErrorKind::UnexpectedEof => {
            CoreError::ImportInvalid("the gzip stream ends early".to_owned())
        }
        _ => CoreError::ImportRead(io::Error::new(error.kind(), error.to_string())),
    }
}

/// Past the cap, of this many bytes, of what it holds.
#[derive(Debug)]
struct CapPassed(u64, Held);

impl std::fmt::Display for CapPassed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("past the import's cap")
    }
}

impl std::error::Error for CapPassed {}

/// A reader that fails once more than its cap has been read.
struct Capped<R> {
    inner: R,
    cap: u64,
    left: u64,
    of: Held,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.left = self
            .left
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::other(CapPassed(self.cap, self.of)))?;
        Ok(n)
    }
}

/// One entry, as a format's reader hands it over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub name: Vec<u8>,
    pub kind: Kind,
    pub apparent: u64,
    pub allocated: u64,
    /// Its modification time, where the file gives one.
    pub mtime_ns: Option<i64>,
    /// Its device, where the file gives one; else its directory's.
    pub dev: Option<u64>,
    /// A hard-linked file's inode number.
    pub ino: Option<u64>,
    /// Its link count: [`NLINK_UNKNOWN`] for a hard link whose file gives
    /// none.
    pub nlink: u32,
    /// Its owner, group and `st_mode`, where the file gives all three.
    pub owner: Option<(u32, u32, u32)>,
    /// A directory the tool could not read, or a file it could not stat.
    pub unreadable: bool,
    /// A directory the tool listed but did not enter.
    pub skipped: Option<Skip>,
    /// An entry an exclude pattern left out, of no kind the file says: it is
    /// counted, not listed, as a walk leaves out an excluded file.
    pub left_out: bool,
}

impl Item {
    /// An entry of `kind` named `name`, with nothing else known.
    pub fn new(name: Vec<u8>, kind: Kind) -> Item {
        Item {
            name,
            kind,
            apparent: 0,
            allocated: 0,
            mtime_ns: None,
            dev: None,
            ino: None,
            nlink: 1,
            owner: None,
            unreadable: false,
            skipped: None,
            left_out: false,
        }
    }
}

/// A directory whose entries are still coming: 24 bytes.
struct Open {
    dir: DirId,
    dev: u64,
    unreadable: bool,
    /// Where its entries start in [`Builder::siblings`].
    start: usize,
}

const _: () = assert!(size_of::<Open>() == 24);

/// An entry of an open directory, kept until the directory closes, when
/// its name is checked against its siblings': 8 bytes.
#[derive(Debug, Clone, Copy)]
struct Sibling {
    /// 31 bits of the name's hash, then a bit set for an entry the tool
    /// could not read, which is an error of its directory, not an entry.
    key: u32,
    /// The entry's index in the arena, or the error's among its errors.
    at: u32,
}

const _: () = assert!(size_of::<Sibling>() == 8);

impl Sibling {
    /// The bit of `key` that marks an error.
    const ERROR: u32 = 1;

    /// The name's hash, without the error's bit.
    fn hash(self) -> u32 {
        self.key >> 1
    }
}

/// Turns a format's entries into the events of a walk, into an arena.
pub(crate) struct Builder {
    arena: Arena,
    open: Vec<Open>,
    /// The entries of every open directory, each directory's in one run
    /// from its [`Open::start`], deeper ones after: a directory's run ends
    /// where the directory opened in it starts, and goes when it closes.
    siblings: Vec<Sibling>,
    limits: Limits,
    /// Entries and errors held, the root's included.
    held: u64,
    next_dir: u32,
    root: Option<Vec<u8>>,
    unreadable_dirs: u64,
    entry_errors: u64,
    skipped_dirs: u64,
    excluded: u64,
    mounts_excluded: u64,
    /// Every entry's sizes so far, added up: at most `i64::MAX`, so that no
    /// total of the roll-up or column of the index can overflow.
    sum_apparent: u64,
    sum_allocated: u64,
}

impl Builder {
    pub fn new(limits: Limits) -> Builder {
        Builder {
            arena: Arena::new(Attrs::Basic),
            open: Vec::new(),
            siblings: Vec::new(),
            limits,
            held: 0,
            next_dir: 0,
            root: None,
            unreadable_dirs: 0,
            entry_errors: 0,
            skipped_dirs: 0,
            excluded: 0,
            mounts_excluded: 0,
            sum_apparent: 0,
            sum_allocated: 0,
        }
    }

    /// The directories open, the root's included.
    pub fn depth(&self) -> usize {
        self.open.len()
    }

    /// Opens a directory, the root first (named by its path): its entries
    /// follow, until [`Builder::close`].
    pub fn open(&mut self, item: &Item) -> Result<(), CoreError> {
        // A root that comes with its owner and mode (ncdu's `-e`): the tree
        // keeps every entry's, as a scan with `--attrs full` keeps them.
        if self.arena.is_empty() && item.owner.is_some() {
            self.arena = Arena::new(Attrs::Full);
        }
        let dir = self.dir_entry(item)?;
        let dev = self.dev(item);
        self.open.push(Open {
            dir,
            dev,
            unreadable: item.unreadable,
            start: self.siblings.len(),
        });
        Ok(())
    }

    /// Closes the directory opened last, once no name comes twice in it.
    pub fn close(&mut self) -> Result<(), CoreError> {
        let open = self
            .open
            .pop()
            .ok_or_else(|| invalid("a directory closes that was not opened"))?;
        self.check_siblings(open.start)?;
        if open.unreadable {
            self.unreadable_dirs += 1;
        }
        self.push(ScanEvent::DirClosed {
            dir: open.dir,
            errno: open.unreadable.then_some(EACCES),
        })
    }

    /// An entry with nothing under it: a file, or a directory with no
    /// entries, one the tool did not enter, or one it could not read.
    pub fn leaf(&mut self, item: &Item) -> Result<(), CoreError> {
        if self.open.is_empty() {
            return Err(invalid("the tree's root is not a directory"));
        }
        if item.left_out {
            self.excluded += 1;
            return Ok(());
        }
        if item.kind == Kind::Dir {
            let skipped = item.skipped;
            let unreadable = item.unreadable;
            let dir = self.dir_entry(item)?;
            if let Some(reason) = skipped {
                self.skipped_dirs += 1;
                match reason {
                    Skip::Excluded | Skip::ExcludedCache => self.excluded += 1,
                    _ => self.mounts_excluded += 1,
                }
                self.push(ScanEvent::Skipped {
                    dir,
                    reason,
                    automount: false,
                })?;
            }
            if unreadable {
                self.unreadable_dirs += 1;
            }
            return self.push(ScanEvent::DirClosed {
                dir,
                errno: unreadable.then_some(EACCES),
            });
        }
        let parent = self.check_name(&item.name, item.unreadable)?;
        if item.unreadable {
            // As a walk reports an entry it could not stat: an error of its
            // directory, not an entry.
            self.entry_errors += 1;
            return self.push(ScanEvent::Error(ScanError {
                dir: parent,
                name: NameRef::new(&item.name),
                errno: EACCES,
            }));
        }
        let dev = self.dev(item);
        let nlink = if item.ino.is_some() {
            item.nlink.max(1)
        } else {
            1
        };
        let mtime_ns = self.mtime(item);
        self.push(ScanEvent::Entry(Entry {
            name: NameRef::new(&item.name),
            parent,
            dir: None,
            kind: item.kind,
            apparent: item.apparent,
            allocated: item.allocated,
            mtime_ns,
            ctime_ns: CTIME_UNKNOWN,
            nlink,
            dev,
            ino: item.ino.unwrap_or(0),
            mnt_id: dev,
            share: if nlink > 1 {
                Share::Hardlink
            } else {
                Share::None
            },
            boundary: Boundary::None,
            flags: Flags::empty(),
            full: full(item),
        }))
    }

    /// The tree read, once every directory is closed.
    pub fn finish(
        self,
        format: ImportFormat,
        scanned_at: Option<i64>,
        size_measure: Option<SizeMeasure>,
    ) -> Result<Imported, CoreError> {
        if !self.open.is_empty() {
            return Err(invalid("the file ends inside a directory"));
        }
        let root = self.root.ok_or_else(|| invalid("the file holds no tree"))?;
        Ok(Imported {
            arena: self.arena,
            format,
            root,
            scanned_at,
            unreadable_dirs: self.unreadable_dirs,
            entry_errors: self.entry_errors,
            skipped_dirs: self.skipped_dirs,
            excluded: self.excluded,
            mounts_excluded: self.mounts_excluded,
            size_measure,
        })
    }

    /// `item`'s modification time, 0 where the file gives none, which the
    /// arena then records ([`Arena::times_absent`]). An entry an exclude
    /// pattern kept the tool from examining has none in any file.
    fn mtime(&mut self, item: &Item) -> i64 {
        item.mtime_ns.unwrap_or_else(|| {
            if item.skipped != Some(Skip::Excluded) {
                self.arena.set_times_absent();
            }
            0
        })
    }

    /// Pushes a directory's entry; its id. It lies as many levels below the
    /// root as there are directories open.
    fn dir_entry(&mut self, item: &Item) -> Result<DirId, CoreError> {
        if self.open.len() as u64 > self.limits.depth {
            let Limits { cap, depth, of, .. } = self.limits;
            return Err(invalid(&format!(
                "a directory lies more than {depth} levels below the root, the deepest {} may nest: a level for each {LEVEL_BYTES} bytes of the {cap} {}; {PAST_LIMITS}",
                of.what(),
                of.whence(),
            )));
        }
        let dir = DirId::new(self.next_dir);
        self.next_dir = self
            .next_dir
            .checked_add(1)
            .ok_or_else(|| invalid("more than 4G directories"))?;
        let (name, parent) = if self.open.is_empty() {
            if self.root.is_some() {
                return Err(invalid("the file holds a second tree"));
            }
            let name = root_name(&item.name)?;
            self.root = Some(item.name.clone());
            (name, DirId::ROOT)
        } else {
            let parent = self.check_name(&item.name, false)?;
            (item.name.clone(), parent)
        };
        let dev = self.dev(item);
        let mtime_ns = self.mtime(item);
        self.push(ScanEvent::Entry(Entry {
            name: NameRef::new(&name),
            parent,
            dir: Some(dir),
            kind: Kind::Dir,
            apparent: item.apparent,
            allocated: item.allocated,
            mtime_ns,
            ctime_ns: CTIME_UNKNOWN,
            nlink: 1,
            dev,
            ino: 0,
            mnt_id: dev,
            share: Share::None,
            boundary: Boundary::None,
            flags: Flags::empty(),
            full: full(item),
        }))?;
        Ok(dir)
    }

    /// `name` checked as the name of the open directory's next entry, or
    /// of its next error, and kept among its siblings for the check at the
    /// directory's close; the directory.
    fn check_name(&mut self, name: &[u8], error: bool) -> Result<DirId, CoreError> {
        if name.is_empty() || name == b"." || name == b".." {
            return Err(invalid(&format!("{:?} is not a name", shown(name))));
        }
        if name.contains(&b'/') || name.contains(&0) {
            return Err(invalid(&format!(
                "the name {:?} holds a slash or a NUL byte",
                shown(name)
            )));
        }
        if name.len() > NAME_BYTES {
            return Err(long_name(name, name.len()));
        }
        let dir = self
            .open
            .last()
            .ok_or_else(|| invalid("an entry outside the tree"))?
            .dir;
        let at = if error {
            self.arena.errors().len()
        } else {
            self.arena.len()
        };
        let at = u32::try_from(at).map_err(|_| invalid("more than 4G entries"))?;
        self.siblings.push(Sibling {
            key: (name_hash(name) << 1) | if error { Sibling::ERROR } else { 0 },
            at,
        });
        Ok(dir)
    }

    /// Refuses a name that comes twice among the entries of the directory
    /// closing, those of [`Builder::siblings`] from `start`, which then go.
    /// They are sorted by hash and then by name, so that equal names lie
    /// side by side: `n log n` for `n` entries, where hashing them into a
    /// set as they came would keep a set for each open directory.
    fn check_siblings(&mut self, start: usize) -> Result<(), CoreError> {
        let Builder {
            arena, siblings, ..
        } = self;
        let name = |sibling: &Sibling| -> &[u8] {
            if sibling.key & Sibling::ERROR == 0 {
                arena.name(EntryIdx::from_raw(sibling.at))
            } else {
                arena.errors()[sibling.at as usize].name.as_bytes()
            }
        };
        let run = siblings.get_mut(start..).unwrap_or_default();
        run.sort_unstable_by(|a, b| a.hash().cmp(&b.hash()).then_with(|| name(a).cmp(name(b))));
        let twice = run.windows(2).find_map(|pair| match pair {
            [a, b] if a.hash() == b.hash() && name(a) == name(b) => Some(name(a)),
            _ => None,
        });
        if let Some(twice) = twice {
            return Err(invalid(&format!(
                "the name {:?} comes twice in one directory",
                shown(twice)
            )));
        }
        siblings.truncate(start);
        Ok(())
    }

    /// `item`'s device: its own, or its directory's.
    fn dev(&self, item: &Item) -> u64 {
        item.dev
            .unwrap_or_else(|| self.open.last().map_or(0, |open| open.dev))
    }

    fn push(&mut self, event: ScanEvent) -> Result<(), CoreError> {
        if matches!(event, ScanEvent::Entry(_) | ScanEvent::Error(_)) {
            self.held += 1;
            if self.held > self.limits.entries {
                let Limits {
                    cap, entries, of, ..
                } = self.limits;
                return Err(invalid(&format!(
                    "the tree holds more than {entries} entries, the most {} may hold: one for each {ENTRY_BYTES} bytes of the {cap} {}; {PAST_LIMITS}",
                    of.what(),
                    of.whence(),
                )));
            }
        }
        if let ScanEvent::Entry(entry) = &event {
            let limit = |sum: u64, size: u64| {
                sum.checked_add(size)
                    .filter(|&total| i64::try_from(total).is_ok())
                    .ok_or_else(|| invalid("the sizes add up to more than 8 EiB"))
            };
            self.sum_apparent = limit(self.sum_apparent, entry.apparent)?;
            self.sum_allocated = limit(self.sum_allocated, entry.allocated)?;
        }
        self.arena.push(event)
    }
}

/// The owner and mode `item` comes with, as a scan's full attributes: no
/// access or creation time, which no format an import reads holds (the
/// index stores neither for an import).
fn full(item: &Item) -> Option<FullAttrs> {
    item.owner.map(|(uid, gid, mode)| FullAttrs {
        atime_ns: 0,
        btime_ns: None,
        mode,
        uid,
        gid,
    })
}

/// The root entry's name: the path's last component, or the path itself
/// for `/`. The whole path is held to [`ROOT_BYTES`] as the file gives it,
/// which also holds the last component within what the arena takes.
fn root_name(path: &[u8]) -> Result<Vec<u8>, CoreError> {
    if path.is_empty() || path.contains(&0) {
        return Err(invalid("the tree's root has no path"));
    }
    check_root(path)?;
    let last = path
        .rsplit(|&b| b == b'/')
        .find(|part| !part.is_empty())
        .unwrap_or(path);
    Ok(last.to_vec())
}

/// Refuses a root path longer than a saved scan's reader reads: 4 KiB, the
/// whole path as the index holds it in the root's row. The import checks
/// the path as the file gives it while it reads the file; the caller
/// checks it again once a relative path is joined to the working
/// directory, as it is saved, before anything is saved.
///
/// # Errors
///
/// [`CoreError::ImportInvalid`], naming the path's length and the limit.
pub fn check_root(path: &[u8]) -> Result<(), CoreError> {
    if path.len() > ROOT_BYTES {
        return Err(long_root(path, path.len()));
    }
    Ok(())
}

/// The refusal of a name that takes `len` bytes, more than [`NAME_BYTES`],
/// and begins with `head`.
fn long_name(head: &[u8], len: usize) -> CoreError {
    invalid(&format!(
        "the name {:?}… takes {len} bytes, more than {NAME_BYTES}, the longest a saved scan reads",
        shown(head)
    ))
}

/// The refusal of a root's path that takes `len` bytes, more than
/// [`ROOT_BYTES`], and begins with `head`.
fn long_root(head: &[u8], len: usize) -> CoreError {
    invalid(&format!(
        "the root's path {:?}… takes {len} bytes, more than {ROOT_BYTES}, the longest a saved scan reads",
        shown(head)
    ))
}

/// 31 bits of a hash of `name`, which sort a directory's names so that
/// equal ones lie side by side; names whose hashes are equal are told
/// apart by their bytes.
fn name_hash(name: &[u8]) -> u32 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    #[allow(clippy::cast_possible_truncation)]
    let low = hasher.finish() as u32;
    low >> 1
}

/// The first 64 bytes of `name`, for a message.
fn shown(name: &[u8]) -> String {
    String::from_utf8_lossy(&name[..name.len().min(64)]).into_owned()
}

/// An [`CoreError::ImportInvalid`] saying `what`.
pub(crate) fn invalid(what: &str) -> CoreError {
    CoreError::ImportInvalid(what.to_owned())
}

/// The kind `st_mode`'s type bits name.
pub(crate) fn kind_of_mode(mode: u64) -> Kind {
    match mode & 0o170_000 {
        0o040_000 => Kind::Dir,
        0o100_000 => Kind::File,
        0o120_000 => Kind::Symlink,
        0o140_000 => Kind::Socket,
        0o010_000 => Kind::Fifo,
        0o020_000 => Kind::Char,
        0o060_000 => Kind::Block,
        _ => Kind::Unknown,
    }
}

#[cfg(test)]
mod tests;
