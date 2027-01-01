//! Reading a directory with `getattrlistbulk(2)`: the attribute request,
//! the decoding of its packed records, and dua-core's CPU-versus-wall probe
//! that hands an I/O-bound directory to the stat queue.
//!
//! A record is the `u32` length, the returned-attributes bitmap, then each
//! requested attribute in bit order, common first, then the directory or the
//! file group (by the object's type), then the extended common group. Under
//! `FSOPT_PACK_INVAL_ATTRS` an attribute the object lacks still takes its
//! place, and the bitmap says which values are real.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::os::fd::BorrowedFd;
use std::time::{Duration, Instant};

use libc::attrgroup_t;

use super::ffi::{self, AttrBuf};
use crate::{Attrs, Boundary, Entry, Flags, FullAttrs, Kind, NameRef, Share, WalkOptions};

/// The filesystem whose entries carry clone ids.
pub(super) const CLONE_FS: &str = "apfs";

/// The bulk buffer: Apple's `fts` uses 32 KiB, dumac 128 KB.
pub(super) const BUFFER_BYTES: usize = 64 * 1024;

/// The filesystem whose folders hold no blocks of their own: HFS+ keeps a
/// folder as records of the volume's catalog file, so `stat` gives it no
/// blocks and `du` counts none, while the `ATTR_DIR_ALLOCSIZE` the kernel
/// makes up for it, for a request without the extended common attributes
/// (no clone ids), is its `ATTR_DIR_DATALENGTH` rounded up to a block.
const FOLDERS_IN_CATALOG: &[u8] = b"hfs";

thread_local! {
    /// Of each device a thread has read a folder on, whether its folders
    /// hold blocks of their own (`FOLDERS_IN_CATALOG`), and the last device
    /// asked, which a directory's records share. A walk's workers end with
    /// it; the thread that starts a walk forgets it all as it reads the
    /// walk's root, by path or held ([`forget_volumes`]).
    static FOLDER_BLOCKS: RefCell<FolderBlocks> = RefCell::new(FolderBlocks::default());
}

#[derive(Default)]
struct FolderBlocks {
    last: Option<(u64, bool)>,
    known: HashMap<u64, bool>,
}

/// Whether the folders of the volume on device `dev` hold blocks of their
/// own: all but HFS+'s. A device first met is looked up in the kernel's
/// record of its mounts (`getfsstat`), which a worker reads again only for
/// a device it has not seen; one the record does not hold keeps the
/// allocation the filesystem reports.
pub(super) fn folders_hold_blocks(dev: u64) -> bool {
    FOLDER_BLOCKS.with_borrow_mut(|cache| {
        if let Some((last, holds)) = cache.last
            && last == dev
        {
            return holds;
        }
        if !cache.known.contains_key(&dev)
            && let Ok(volumes) = ffi::mounted_volumes()
        {
            for fs in &volumes {
                let name = fs.f_fstypename.map(libc::c_char::cast_unsigned);
                let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
                cache
                    .known
                    .insert(ffi::fsid_dev(fs), &name[..len] != FOLDERS_IN_CATALOG);
            }
        }
        let holds = *cache.known.entry(dev).or_insert(true);
        cache.last = Some((dev, holds));
        holds
    })
}

/// Forgets what this thread learnt of the volumes' folders: a device number
/// may name another volume since (an image detached, and another attached
/// in its place), so each walk looks its devices up afresh. Called as a walk
/// reads its root, by path (`MacProvider::root`) or held
/// ([`held_entry`](super::held::held_entry)).
pub(super) fn forget_volumes() {
    FOLDER_BLOCKS.take();
}

/// Has this thread take device `dev`'s folders to hold blocks of their own,
/// or not, as a walk before might have learnt of another volume.
#[cfg(test)]
pub(super) fn assume_folder_blocks(dev: u64, holds: bool) {
    FOLDER_BLOCKS.with_borrow_mut(|cache| {
        cache.known.insert(dev, holds);
        cache.last = Some((dev, holds));
    });
}

/// `st_blocks` counts 512-byte units, and `du` sums them.
const BLOCK: u64 = 512;

/// The common attributes of the basic set, in packing order after
/// `ATTR_CMN_RETURNED_ATTRS` (and `ATTR_CMN_ERROR` in a bulk read).
const COMMON: attrgroup_t = libc::ATTR_CMN_RETURNED_ATTRS
    | libc::ATTR_CMN_NAME
    | libc::ATTR_CMN_DEVID
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_MODTIME
    | libc::ATTR_CMN_CHGTIME
    | libc::ATTR_CMN_FLAGS
    | libc::ATTR_CMN_FILEID;
const DIR: attrgroup_t = libc::ATTR_DIR_LINKCOUNT
    | libc::ATTR_DIR_MOUNTSTATUS
    | libc::ATTR_DIR_ALLOCSIZE
    | libc::ATTR_DIR_DATALENGTH;
const FILE: attrgroup_t =
    libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;
/// The common attributes `--attrs full` adds: creation and access times,
/// owner, group and permissions. They come in the same records.
const FULL: attrgroup_t = libc::ATTR_CMN_CRTIME
    | libc::ATTR_CMN_ACCTIME
    | libc::ATTR_CMN_OWNERID
    | libc::ATTR_CMN_GRPID
    | libc::ATTR_CMN_ACCESSMASK;
/// Of those, what an entry cannot be built without; a filesystem without
/// creation times leaves `btime` empty instead.
const REQUIRED_FULL: attrgroup_t = FULL & !libc::ATTR_CMN_CRTIME;
/// The extended common attributes `--clones` adds, under
/// `FSOPT_ATTR_CMN_EXTENDED`.
const CLONES: attrgroup_t = libc::ATTR_CMNEXT_CLONEID | libc::ATTR_CMNEXT_EXT_FLAGS;

/// The attributes an entry cannot be built without; when the filesystem
/// leaves one out, the entry is read again with `lstat`.
const REQUIRED_COMMON: attrgroup_t = COMMON & !libc::ATTR_CMN_RETURNED_ATTRS;
const REQUIRED_DIR: attrgroup_t = libc::ATTR_DIR_ALLOCSIZE | libc::ATTR_DIR_DATALENGTH;
const REQUIRED_FILE: attrgroup_t =
    libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;

/// `ATTR_DIR_MOUNTSTATUS`: the directory is a mount point.
const DIR_MNTSTATUS_MNTPOINT: u32 = libc::DIR_MNTSTATUS_MNTPOINT;

/// An attribute request: the attribute list and the options for it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Request {
    pub(super) attrs: libc::attrlist,
    pub(super) options: u32,
    /// A bulk read, which does not cross mounts.
    pub(super) bulk: bool,
}

impl Request {
    /// The request of a bulk read under `opts`.
    pub(super) fn bulk(opts: &WalkOptions) -> Request {
        let mut request = Request::single(opts);
        request.attrs.commonattr |= ffi::ATTR_CMN_ERROR;
        request.options &= !libc::FSOPT_NOFOLLOW;
        request.bulk = true;
        request
    }

    /// The request for one entry by name or path (`getattrlistat`,
    /// `getattrlist`), which takes no `ATTR_CMN_ERROR` and does not follow a
    /// final symlink.
    pub(super) fn single(opts: &WalkOptions) -> Request {
        let mut request = Request {
            attrs: libc::attrlist {
                bitmapcount: libc::ATTR_BIT_MAP_COUNT,
                reserved: 0,
                commonattr: COMMON,
                volattr: 0,
                dirattr: DIR,
                fileattr: FILE,
                forkattr: 0,
            },
            // FSOPT_RETURN_REALDEV: the device of the volume itself. The
            // System and Data volumes of macOS's boot volume group share
            // one st_dev; their real devices differ, so the device can stand
            // for the volume (the mount id) and keep inodes of the two apart.
            options: libc::FSOPT_PACK_INVAL_ATTRS
                | libc::FSOPT_NOFOLLOW
                | libc::FSOPT_RETURN_REALDEV,
            bulk: false,
        };
        // ATTR_CMNEXT_PRIVATESIZE is not asked for: it added 36% to a warm
        // T1 scan (P1-BENCH-02, bench/results/clone-attributes-macos.json).
        if opts.clones {
            request.attrs.forkattr = CLONES;
            request.options |= libc::FSOPT_ATTR_CMN_EXTENDED;
        }
        if opts.attrs == Attrs::Full {
            request.attrs.commonattr |= FULL;
        }
        request
    }

    /// Whether the request asks for the `--attrs full` set.
    pub(super) fn full(&self) -> bool {
        self.attrs.commonattr & FULL == FULL
    }

    /// Whether the request asks for extended common attributes, which some
    /// filesystems refuse.
    pub(super) fn extended(&self) -> bool {
        self.attrs.forkattr != 0
    }

    /// The request without the extended common attributes.
    pub(super) fn without_extended(mut self) -> Request {
        self.attrs.forkattr = 0;
        self.options &= !libc::FSOPT_ATTR_CMN_EXTENDED;
        self
    }
}

/// A time as `getattrlist` packs it: a `struct timespec`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Timespec {
    pub(super) sec: i64,
    pub(super) nsec: i64,
}

impl Timespec {
    /// Unix nanoseconds, saturating at the ends of `i64`.
    pub(super) fn ns(self) -> i64 {
        let ns = i128::from(self.sec) * 1_000_000_000 + i128::from(self.nsec);
        i64::try_from(ns).unwrap_or(if ns < 0 { i64::MIN } else { i64::MAX })
    }
}

/// One decoded record. Values the bitmap does not mark returned are left at
/// their packed defaults; [`Record::entry`] checks the bitmap.
#[derive(Debug, Clone, Default)]
pub(super) struct Record<'a> {
    pub(super) returned: [attrgroup_t; 5],
    pub(super) error: u32,
    pub(super) name: Option<&'a [u8]>,
    pub(super) dev: i32,
    pub(super) objtype: u32,
    pub(super) crtime: Timespec,
    pub(super) mtime: Timespec,
    pub(super) ctime: Timespec,
    pub(super) atime: Timespec,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) access: u32,
    pub(super) flags: u32,
    pub(super) ino: u64,
    pub(super) links: u32,
    pub(super) mount_status: u32,
    pub(super) alloc: u64,
    pub(super) len: u64,
    pub(super) clone_id: u64,
    pub(super) ext_flags: u64,
}

/// What a record became.
#[derive(Debug)]
pub(super) enum Decoded {
    /// A complete entry.
    Entry(Entry),
    /// The entry's attributes are incomplete, or describe what lies beneath
    /// a mount point: it is read again by name.
    Restat(NameRef, Option<Boundary>),
    /// The entry was listed but could not be read.
    Error(NameRef, i32),
    /// The record has no name; nothing can be said about it.
    Nameless,
}

const COMMON_GROUP: usize = 0;
const DIR_GROUP: usize = 2;
const FILE_GROUP: usize = 3;
const FORK_GROUP: usize = 4;

impl Record<'_> {
    fn has(&self, group: usize, attrs: attrgroup_t) -> bool {
        self.returned[group] & attrs == attrs
    }

    /// The entry this record describes.
    pub(super) fn decode(&self, request: &Request) -> Decoded {
        let Some(name) = self
            .name
            .filter(|_| self.has(COMMON_GROUP, libc::ATTR_CMN_NAME))
        else {
            return Decoded::Nameless;
        };
        let name = NameRef::new(name);
        if self.error != 0 {
            return Decoded::Error(name, i32::try_from(self.error).unwrap_or(i32::MAX));
        }
        match self.entry(name, request) {
            Ok(entry) => Decoded::Entry(entry),
            Err((name, boundary)) => Decoded::Restat(name, boundary),
        }
    }

    /// The entry, or its name back when it must be read again by name.
    fn entry(
        &self,
        name: NameRef,
        request: &Request,
    ) -> Result<Entry, (NameRef, Option<Boundary>)> {
        if !self.has(COMMON_GROUP, REQUIRED_COMMON) {
            return Err((name, None));
        }
        let kind = kind(self.objtype);
        let mount_point = kind == Kind::Dir
            && self.has(DIR_GROUP, libc::ATTR_DIR_MOUNTSTATUS)
            && self.mount_status & DIR_MNTSTATUS_MNTPOINT != 0;
        // A firmlink's record describes the link on the System volume; read
        // by name, it resolves to the directory it shows on the Data volume.
        // A bulk read does not cross mounts: a mount point's record describes
        // the directory beneath it, not the mounted root. Both are read
        // again by name, whatever else the record holds.
        if request.bulk && self.flags & ffi::SF_FIRMLINK != 0 {
            return Err((name, Some(Boundary::Firmlink)));
        }
        if request.bulk && mount_point {
            return Err((name, Some(Boundary::Mount)));
        }
        let complete = if kind == Kind::Dir {
            self.has(DIR_GROUP, REQUIRED_DIR)
        } else {
            self.has(FILE_GROUP, REQUIRED_FILE)
        } && (!request.full() || self.has(COMMON_GROUP, REQUIRED_FULL));
        if !complete {
            return Err((name, None));
        }
        let dev = dev(self.dev);
        let folder = kind == Kind::Dir;
        let allocated = if folder && !folders_hold_blocks(dev) {
            0
        } else {
            self.alloc.div_ceil(BLOCK) * BLOCK
        };
        let mut entry = build(Fields {
            name,
            kind,
            apparent: self.len,
            allocated,
            mtime_ns: self.mtime.ns(),
            ctime_ns: self.ctime.ns(),
            nlink: self.links,
            dev,
            mnt_id: dev,
            ino: self.ino,
            bsd_flags: self.flags,
            ext_flags: self
                .has(FORK_GROUP, libc::ATTR_CMNEXT_EXT_FLAGS)
                .then_some(self.ext_flags),
            clone_id: self
                .has(FORK_GROUP, libc::ATTR_CMNEXT_CLONEID)
                .then_some(self.clone_id),
            full: request.full().then(|| FullAttrs {
                atime_ns: self.atime.ns(),
                btime_ns: self
                    .has(COMMON_GROUP, libc::ATTR_CMN_CRTIME)
                    .then(|| self.crtime.ns()),
                mode: mode(kind, self.access),
                uid: self.uid,
                gid: self.gid,
            }),
        });
        // Read by name, a mount point is the mounted volume's root, marked
        // as Linux marks one.
        if mount_point {
            entry.boundary = Boundary::Mount;
            entry.flags |= Flags::MOUNT_ROOT;
        }
        // A folder's own link count: above 1 for an HFS+ folder with hard
        // links (Time Machine's), which the walk enters through one link.
        if folder && self.has(DIR_GROUP, libc::ATTR_DIR_LINKCOUNT) && self.links > 1 {
            entry.share = Share::Hardlink;
        }
        Ok(entry)
    }
}

/// An `st_mode`: the type bits of `kind` and the permission bits of
/// `ATTR_CMN_ACCESSMASK`, which holds only the latter.
pub(super) fn mode(kind: Kind, access: u32) -> u32 {
    let format = match kind {
        Kind::Dir => libc::S_IFDIR,
        Kind::File => libc::S_IFREG,
        Kind::Symlink => libc::S_IFLNK,
        Kind::Socket => libc::S_IFSOCK,
        Kind::Fifo => libc::S_IFIFO,
        Kind::Char => libc::S_IFCHR,
        Kind::Block => libc::S_IFBLK,
        Kind::Unknown => 0,
    };
    u32::from(format) | (access & 0o7777)
}

/// The kind of a vnode type.
pub(super) fn kind(objtype: u32) -> Kind {
    match objtype {
        ffi::VREG => Kind::File,
        ffi::VDIR => Kind::Dir,
        ffi::VLNK => Kind::Symlink,
        ffi::VSOCK => Kind::Socket,
        ffi::VFIFO => Kind::Fifo,
        ffi::VCHR => Kind::Char,
        ffi::VBLK => Kind::Block,
        _ => Kind::Unknown,
    }
}

/// A `dev_t` as `std::os::unix::fs::MetadataExt::dev` reports it: macOS's
/// signed 32-bit value, sign-extended.
pub(super) fn dev(dev: i32) -> u64 {
    i64::from(dev).cast_unsigned()
}

/// What both readers, the bulk records and `lstat`, know of an entry.
pub(super) struct Fields {
    pub(super) name: NameRef,
    pub(super) kind: Kind,
    pub(super) apparent: u64,
    pub(super) allocated: u64,
    pub(super) mtime_ns: i64,
    pub(super) ctime_ns: i64,
    pub(super) nlink: u32,
    pub(super) dev: u64,
    /// The volume's id: `ATTR_CMN_FSID`, or the device where it is unknown.
    pub(super) mnt_id: u64,
    pub(super) ino: u64,
    /// `st_flags` / `ATTR_CMN_FLAGS`.
    pub(super) bsd_flags: u32,
    /// `ATTR_CMNEXT_EXT_FLAGS` and `ATTR_CMNEXT_CLONEID`, when they were
    /// asked for (`--clones`) and returned.
    pub(super) ext_flags: Option<u64>,
    pub(super) clone_id: Option<u64>,
    /// The `--attrs full` attributes, when they were asked for.
    pub(super) full: Option<FullAttrs>,
}

/// The entry both readers build from what they read, so the two agree
/// field for field.
pub(super) fn build(fields: Fields) -> Entry {
    let Fields {
        name,
        kind,
        apparent,
        allocated,
        mtime_ns,
        ctime_ns,
        nlink,
        dev,
        mnt_id,
        ino,
        bsd_flags,
        ext_flags,
        clone_id,
        full,
    } = fields;
    // Devices, sockets and pipes hold no blocks of their own.
    let allocated = match kind {
        Kind::Socket | Kind::Fifo | Kind::Char | Kind::Block => 0,
        _ => allocated,
    };
    let ext = ext_flags.unwrap_or(0);
    let mut flags = Flags::empty();
    flags.set(Flags::DATALESS, bsd_flags & ffi::SF_DATALESS != 0);
    flags.set(Flags::COMPRESSED, bsd_flags & libc::UF_COMPRESSED != 0);
    flags.set(Flags::SPARSE, ext & ffi::EF_IS_SPARSE != 0);
    flags.set(Flags::PURGEABLE, ext & ffi::EF_IS_PURGEABLE != 0);
    flags.set(Flags::MAY_SHARE, ext & ffi::EF_MAY_SHARE_BLOCKS != 0);
    flags.set(Flags::SHARES_ALL, ext & ffi::EF_SHARES_ALL_BLOCKS != 0);
    // Every APFS file has a clone id, cloned or not, and a clone that has
    // been modified gets a new one while still sharing some blocks. So the
    // id names a group only for a file that shares all its blocks; one that
    // only may share some is sized as an upper bound.
    let share = if kind == Kind::Dir {
        Share::None
    } else if let Some(id) = clone_id.filter(|&id| id != 0 && flags.contains(Flags::SHARES_ALL)) {
        Share::Clone(id)
    } else if flags.contains(Flags::MAY_SHARE) {
        Share::MayShare
    } else if nlink > 1 {
        Share::Hardlink
    } else {
        Share::None
    };
    Entry {
        name,
        parent: crate::DirId::ROOT,
        dir: None,
        kind,
        apparent,
        allocated,
        mtime_ns,
        ctime_ns,
        nlink,
        dev,
        ino,
        mnt_id,
        share,
        boundary: Boundary::None,
        flags,
        full,
    }
}

/// Reads the packed values of a record in order.
struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let end = self.at.checked_add(N)?;
        let bytes = self.bytes.get(self.at..end)?.try_into().ok()?;
        self.at = end;
        Some(bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_ne_bytes)
    }

    fn i32(&mut self) -> Option<i32> {
        self.take().map(i32::from_ne_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_ne_bytes)
    }

    fn i64(&mut self) -> Option<i64> {
        self.take().map(i64::from_ne_bytes)
    }

    fn timespec(&mut self) -> Option<Timespec> {
        Some(Timespec {
            sec: self.i64()?,
            nsec: self.i64()?,
        })
    }

    /// An `attrreference_t`'s data: its offset is relative to the reference
    /// itself. A trailing NUL is dropped.
    fn reference(&mut self) -> Option<&'a [u8]> {
        let at = self.at;
        let offset = self.i32()?;
        let len = usize::try_from(self.u32()?).ok()?;
        let start = at.checked_add_signed(isize::try_from(offset).ok()?)?;
        let data = self.bytes.get(start..start.checked_add(len)?)?;
        Some(data.strip_suffix(&[0]).unwrap_or(data))
    }
}

/// The record at the start of `bytes`, and its length.
pub(super) fn record_len(bytes: &[u8]) -> Option<usize> {
    let len = usize::try_from(u32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?)).ok()?;
    (len >= 24 && len <= bytes.len()).then_some(len)
}

/// Decodes one record packed for `request`. `None` when the record is cut
/// short; a well-formed record never is.
pub(super) fn parse<'a>(record: &'a [u8], request: &Request) -> Option<Record<'a>> {
    let attrs = &request.attrs;
    let mut c = Cursor {
        bytes: record,
        at: 4,
    };
    let mut r = Record {
        returned: [c.u32()?, c.u32()?, c.u32()?, c.u32()?, c.u32()?],
        ..Record::default()
    };
    let common = attrs.commonattr;
    if r.returned[COMMON_GROUP] & ffi::ATTR_CMN_ERROR != 0 {
        r.error = c.u32()?;
    }
    if common & libc::ATTR_CMN_NAME != 0 {
        r.name = c.reference();
    }
    if r.error != 0 {
        // Only the name matters for an entry that could not be read, and
        // the record need not hold the attributes after it.
        return Some(r);
    }
    if common & libc::ATTR_CMN_DEVID != 0 {
        r.dev = c.i32()?;
    }

    if common & libc::ATTR_CMN_OBJTYPE != 0 {
        r.objtype = c.u32()?;
    }
    if common & libc::ATTR_CMN_CRTIME != 0 {
        r.crtime = c.timespec()?;
    }
    if common & libc::ATTR_CMN_MODTIME != 0 {
        r.mtime = c.timespec()?;
    }
    if common & libc::ATTR_CMN_CHGTIME != 0 {
        r.ctime = c.timespec()?;
    }
    if common & libc::ATTR_CMN_ACCTIME != 0 {
        r.atime = c.timespec()?;
    }
    if common & libc::ATTR_CMN_OWNERID != 0 {
        r.uid = c.u32()?;
    }
    if common & libc::ATTR_CMN_GRPID != 0 {
        r.gid = c.u32()?;
    }
    if common & libc::ATTR_CMN_ACCESSMASK != 0 {
        r.access = c.u32()?;
    }
    if common & libc::ATTR_CMN_FLAGS != 0 {
        r.flags = c.u32()?;
    }
    if common & libc::ATTR_CMN_FILEID != 0 {
        r.ino = c.u64()?;
    }
    if r.objtype == ffi::VDIR {
        let dir = attrs.dirattr;
        if dir & libc::ATTR_DIR_LINKCOUNT != 0 {
            r.links = c.u32()?;
        }
        if dir & libc::ATTR_DIR_MOUNTSTATUS != 0 {
            r.mount_status = c.u32()?;
        }
        if dir & libc::ATTR_DIR_ALLOCSIZE != 0 {
            r.alloc = c.u64()?;
        }
        if dir & libc::ATTR_DIR_DATALENGTH != 0 {
            r.len = c.u64()?;
        }
    } else {
        let file = attrs.fileattr;
        if file & libc::ATTR_FILE_LINKCOUNT != 0 {
            r.links = c.u32()?;
        }
        if file & libc::ATTR_FILE_ALLOCSIZE != 0 {
            r.alloc = c.u64()?;
        }
        if file & libc::ATTR_FILE_DATALENGTH != 0 {
            r.len = c.u64()?;
        }
    }
    let fork = attrs.forkattr;
    if fork & libc::ATTR_CMNEXT_CLONEID != 0 {
        r.clone_id = c.u64()?;
    }
    if fork & libc::ATTR_CMNEXT_EXT_FLAGS != 0 {
        r.ext_flags = c.u64()?;
    }
    Some(r)
}

/// Where the probe's clocks come from. Tests stand in a clock on which
/// every refill waits, to drive the switch to the stat queue.
pub(super) trait Clock {
    /// The calling thread's CPU time so far, when it can be read.
    fn cpu(&self) -> Option<Duration>;
    /// The wall clock.
    fn now(&self) -> Instant;
}

/// The thread's CPU clock and the monotonic wall clock.
pub(super) struct Clocks;

impl Clock for Clocks {
    fn cpu(&self) -> Option<Duration> {
        ffi::thread_cpu_time()
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// dua-core's probe: a bulk refill that spends less than half its wall time
/// on the CPU was waiting on I/O, and two such refills in a row at the start
/// of a directory hand it to the stat queue, where every worker can wait on
/// its entries at once (dua-cli measured 2.5x on a >1M-entry directory).
/// The ratio needs no latency threshold, so a slow CPU never looks like slow
/// I/O.
#[derive(Debug, Default)]
pub(super) struct Probe {
    samples: u8,
    waiting: u8,
}

impl Probe {
    /// Records one refill; true once the directory should go to the stat
    /// queue. A refill that was not waiting, or a CPU clock that could not
    /// be read or went backwards, ends the probe.
    pub(super) fn sample(&mut self, cpu: Option<Duration>, wall: Duration) -> bool {
        if self.samples >= 2 {
            return false;
        }
        self.samples += 1;
        let waiting = cpu.is_some_and(|cpu| !cpu.is_zero() && cpu < wall / 2);
        if waiting {
            self.waiting += 1;
        } else {
            self.samples = 2;
        }
        self.waiting >= 2
    }

    /// Whether the probe is still taking samples.
    pub(super) fn active(&self) -> bool {
        self.samples < 2
    }
}

/// How a bulk read of a directory ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Every entry was read.
    Done,
    /// The filesystem does not do bulk reads (`ENOTSUP`, `EINVAL`).
    Unsupported,
    /// The probe found the directory I/O-bound after its first two refills.
    /// The records of those refills were handed over; the rest were not
    /// read.
    IoBound,
    /// The directory can be listed but not searched (`EACCES` on the first
    /// read): its names are known, but none of its entries can be read.
    Unsearchable,
}

/// Reads the records of the directory open on `dir`, handing each one to
/// `each` as soon as its refill is decoded, so no listing of the whole
/// directory is ever held. With `probe`, the first two refills are timed on
/// its clocks. `each` is also told whether the probe has settled: once it
/// has, no switch to the stat queue can follow, so what was handed over may
/// be passed on.
pub(super) fn read(
    dir: BorrowedFd<'_>,
    opts: &WalkOptions,
    buf: &mut AttrBuf,
    probe: Option<&dyn Clock>,
    each: &mut dyn FnMut(Decoded, bool),
) -> io::Result<Outcome> {
    let mut request = Request::bulk(opts);
    let mut timer = Probe::default();
    let mut fills = 0usize;
    loop {
        let timing = probe
            .filter(|_| timer.active())
            .map(|clock| (clock, clock.cpu(), clock.now()));
        let count = match ffi::getattrlistbulk(dir, &request.attrs, buf, u64::from(request.options))
        {
            Ok(0) => return Ok(Outcome::Done),
            Ok(count) => count,
            Err(e) if request.extended() && unsupported(&e) => {
                // Some filesystems refuse the extended attributes alone;
                // nothing was read, so asking again without them is safe.
                request = request.without_extended();
                continue;
            }
            Err(e) if fills == 0 && unsupported(&e) => return Ok(Outcome::Unsupported),
            Err(e) if fills == 0 && e.raw_os_error() == Some(libc::EACCES) => {
                return Ok(Outcome::Unsearchable);
            }
            Err(e) => return Err(e),
        };
        fills += 1;
        // Timed around the call alone: decoding is CPU work of our own.
        let switch = timing.is_some_and(|(clock, cpu_start, start)| {
            let cpu = cpu_start.and_then(|s| clock.cpu()?.checked_sub(s));
            timer.sample(cpu, clock.now().saturating_duration_since(start))
        });
        // No switch can follow a refill the probe did not take, or the last
        // one it took if that one did not switch.
        let settled = !switch && (probe.is_none() || !timer.active());
        let mut bytes = buf.bytes();
        for _ in 0..count {
            let Some(len) = record_len(bytes) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "getattrlistbulk returned a record longer than its buffer",
                ));
            };
            let decoded =
                parse(&bytes[..len], &request).map_or(Decoded::Nameless, |r| r.decode(&request));
            each(decoded, settled);
            bytes = &bytes[len..];
        }
        if switch {
            return Ok(Outcome::IoBound);
        }
    }
}

/// Whether an error means the filesystem cannot serve the request.
pub(super) fn unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)
    ) || error.kind() == io::ErrorKind::Unsupported
}
