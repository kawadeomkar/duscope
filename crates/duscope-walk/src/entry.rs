//! The record a provider fills for every directory entry, and the events a
//! walk delivers to its sink.
//!
//! `Entry` is the transport record. The arena stores a 48-byte record of its
//! own (P1-CORE-01) and keeps `dev`/`ino` and clone ids in side maps.

use std::ffi::OsStr;
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use bitflags::bitflags;

use crate::ScanError;

/// A directory's id within one walk. Ids are dense: the root is
/// [`DirId::ROOT`], and the walk numbers every other directory as it
/// discovers it, so a side table indexed by [`DirId::index`] has no holes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DirId(u32);

impl DirId {
    /// The walk root's id.
    pub const ROOT: DirId = DirId(0);

    /// The id with this number.
    #[must_use]
    pub const fn new(id: u32) -> DirId {
        DirId(id)
    }

    /// The id as a number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }

    /// The id as an index into a side table.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// An entry's name: the bytes the directory listing returned. Names are bytes
/// on both platforms and are never decoded here; the envelope decides how to
/// show a name that is not valid UTF-8. A name of up to 22 bytes, which is
/// most names, is held in place, so listing a directory allocates nothing
/// per name; a longer one is boxed. Either way it takes 24 bytes.
#[derive(Clone)]
pub struct NameRef(Repr);

/// The longest name held in place.
const INLINE: usize = 22;

#[derive(Clone)]
enum Repr {
    Inline { len: u8, bytes: [u8; INLINE] },
    Boxed(Box<[u8]>),
}

impl NameRef {
    /// A name holding a copy of these bytes.
    #[must_use]
    pub fn new(bytes: &[u8]) -> NameRef {
        match u8::try_from(bytes.len()) {
            Ok(len) if bytes.len() <= INLINE => {
                let mut inline = [0u8; INLINE];
                inline[..bytes.len()].copy_from_slice(bytes);
                NameRef(Repr::Inline { len, bytes: inline })
            }
            _ => NameRef(Repr::Boxed(bytes.into())),
        }
    }

    /// The name's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            Repr::Inline { len, bytes } => &bytes[..usize::from(*len)],
            Repr::Boxed(bytes) => bytes,
        }
    }

    /// The name as an `OsStr`, for joining onto a path.
    #[must_use]
    pub fn as_os_str(&self) -> &OsStr {
        OsStr::from_bytes(self.as_bytes())
    }
}

impl PartialEq for NameRef {
    fn eq(&self, other: &NameRef) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Eq for NameRef {}

impl PartialOrd for NameRef {
    fn partial_cmp(&self, other: &NameRef) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NameRef {
    fn cmp(&self, other: &NameRef) -> std::cmp::Ordering {
        self.as_bytes().cmp(other.as_bytes())
    }
}

impl std::hash::Hash for NameRef {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_bytes().hash(state);
    }
}

impl fmt::Debug for NameRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{}\"", self.as_bytes().escape_ascii())
    }
}

impl From<&[u8]> for NameRef {
    fn from(bytes: &[u8]) -> NameRef {
        NameRef::new(bytes)
    }
}

impl From<&OsStr> for NameRef {
    fn from(name: &OsStr) -> NameRef {
        NameRef::new(name.as_bytes())
    }
}

impl From<&str> for NameRef {
    fn from(name: &str) -> NameRef {
        NameRef::new(name.as_bytes())
    }
}

/// What an entry is. A symlink is its own entry and is never followed by
/// default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A directory.
    Dir,
    /// A regular file.
    File,
    /// A symbolic link.
    Symlink,
    /// A Unix-domain socket.
    Socket,
    /// A named pipe.
    Fifo,
    /// A character device.
    Char,
    /// A block device.
    Block,
    /// A type the platform did not report.
    Unknown,
}

/// Whether an entry's blocks may be shared with another entry, for the
/// hard-link and clone charging of the roll-up. A hard-linked file that is
/// also a clone reports `Clone`: the clone group decides its sharing, and
/// its `nlink` above 1 still tells the roll-up it is linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Share {
    /// Nothing is shared.
    None,
    /// A non-directory with more than one link, or a directory with more
    /// than one hard link where the platform reports a directory's own link
    /// count (macOS, `ATTR_DIR_LINKCOUNT`: HFS+ folders Time Machine
    /// linked). A directory's `nlink` is then that count.
    Hardlink,
    /// A member of the clone group with this id (APFS, under `--clones`).
    Clone(u64),
    /// The filesystem says the blocks may be shared but names no group.
    MayShare,
}

/// Whether an entry sits on a boundary between filesystems or trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Boundary {
    /// An ordinary entry.
    None,
    /// The root of another mount.
    Mount,
    /// A macOS firmlink into the Data volume.
    Firmlink,
    /// A btrfs subvolume.
    Subvolume,
    /// A bind mount.
    Bind,
}

bitflags! {
    /// Facts about an entry's storage. A platform leaves the bits it cannot
    /// know at 0. The bit values are stored in the index's `flags` columns, so
    /// they never change.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct Flags: u32 {
        /// The file has holes.
        const SPARSE = 1 << 0;
        /// The file is stored compressed.
        const COMPRESSED = 1 << 1;
        /// A cloud placeholder whose data is not on the disk.
        const DATALESS = 1 << 2;
        /// The system may delete the file to free space.
        const PURGEABLE = 1 << 3;
        /// The file's blocks may be shared with a clone.
        const MAY_SHARE = 1 << 4;
        /// Every block of the file is shared with a clone.
        const SHARES_ALL = 1 << 5;
        /// The entry is the root of a mount.
        const MOUNT_ROOT = 1 << 6;
        /// The entry is a btrfs subvolume.
        const SUBVOLUME = 1 << 7;
    }
}

/// The attributes `--attrs full` adds, read by the same syscalls as the basic
/// set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FullAttrs {
    /// Last access time, Unix nanoseconds.
    pub atime_ns: i64,
    /// Creation time, Unix nanoseconds, where the filesystem records one.
    pub btime_ns: Option<i64>,
    /// File type and permission bits, as in `st_mode`.
    pub mode: u32,
    /// Owner user id.
    pub uid: u32,
    /// Owner group id.
    pub gid: u32,
}

/// A file's extents, as [`extents`](crate::extents) reads them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Extents {
    /// Bytes in the file's extents.
    pub mapped: u64,
    /// Of those, bytes in extents the filesystem shares with another file
    /// or a snapshot.
    pub shared: u64,
}

/// One entry as [`CheckedDir::stat`](crate::CheckedDir::stat) reads it,
/// through its directory's descriptor and without following a link: a
/// symbolic link is the link. The device is `st_dev`, as
/// `std::os::unix::fs::MetadataExt::dev` reports it, which a handle
/// carries and `clean` compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryStat {
    /// Its device.
    pub dev: u64,
    /// Its inode number.
    pub ino: u64,
    /// Its kind.
    pub kind: Kind,
    /// `st_mode`: the kind and the permission bits.
    pub mode: u32,
    /// Its hard-link count.
    pub nlink: u64,
    /// Its owner.
    pub uid: u32,
    /// Its group.
    pub gid: u32,
    /// Its length in bytes.
    pub size: u64,
    /// Its 512-byte blocks on disk.
    pub blocks: u64,
    /// The last access, Unix nanoseconds.
    pub atime_ns: i64,
    /// The last change to its content.
    pub mtime_ns: i64,
    /// The last change to its inode.
    pub ctime_ns: i64,
    /// Its creation, where the system records it.
    pub btime_ns: Option<i64>,
}

impl EntryStat {
    /// Its device and inode: what a handle names an object by.
    pub fn ident(&self) -> (u64, u64) {
        (self.dev, self.ino)
    }

    /// `meta`, read by path (`std::fs::symlink_metadata`), as it holds it.
    pub fn from_metadata(meta: &std::fs::Metadata) -> EntryStat {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let kind = meta.file_type();
        let ns = |secs: i64, nsec: i64| secs.saturating_mul(1_000_000_000).saturating_add(nsec);
        EntryStat {
            dev: meta.dev(),
            ino: meta.ino(),
            kind: if kind.is_dir() {
                Kind::Dir
            } else if kind.is_file() {
                Kind::File
            } else if kind.is_symlink() {
                Kind::Symlink
            } else if kind.is_socket() {
                Kind::Socket
            } else if kind.is_fifo() {
                Kind::Fifo
            } else if kind.is_char_device() {
                Kind::Char
            } else if kind.is_block_device() {
                Kind::Block
            } else {
                Kind::Unknown
            },
            mode: meta.mode(),
            nlink: meta.nlink(),
            uid: meta.uid(),
            gid: meta.gid(),
            size: meta.len(),
            blocks: meta.blocks(),
            atime_ns: ns(meta.atime(), meta.atime_nsec()),
            mtime_ns: ns(meta.mtime(), meta.mtime_nsec()),
            ctime_ns: ns(meta.ctime(), meta.ctime_nsec()),
            btime_ns: meta.created().ok().and_then(|t| {
                let since = t.duration_since(std::time::UNIX_EPOCH).ok()?;
                i64::try_from(since.as_nanos()).ok()
            }),
        }
    }
}

/// One directory entry, as a provider reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The entry's name in its parent directory.
    pub name: NameRef,
    /// The directory the entry is in. The walk root is its own parent.
    pub parent: DirId,
    /// For a directory, the id its children name as `parent`; `None` for
    /// every other kind. The walk assigns it.
    pub dir: Option<DirId>,
    /// What the entry is.
    pub kind: Kind,
    /// Apparent size in bytes: a file's length, a symlink's target length.
    pub apparent: u64,
    /// Bytes allocated on disk.
    pub allocated: u64,
    /// Last modification time, Unix nanoseconds.
    pub mtime_ns: i64,
    /// Last inode change time, Unix nanoseconds.
    pub ctime_ns: i64,
    /// Hard-link count. A directory's says how many links it has only
    /// where its `share` is [`Share::Hardlink`]; elsewhere it is what the
    /// platform reports (`st_nlink`: on most filesystems 2 and one for each
    /// subdirectory; `ATTR_DIR_LINKCOUNT` on macOS: 1).
    pub nlink: u32,
    /// Device id. On macOS it is the volume's own device
    /// (`FSOPT_RETURN_REALDEV`), which inside a volume group differs from
    /// the group's shared `st_dev`: a later `(dev, ino)` check against
    /// `lstat` must read the device the same way.
    pub dev: u64,
    /// Inode number.
    pub ino: u64,
    /// Mount id, for mount-boundary decisions.
    pub mnt_id: u64,
    /// Whether the entry's blocks may be shared.
    pub share: Share,
    /// Whether the entry is on a filesystem boundary.
    pub boundary: Boundary,
    /// Storage facts.
    pub flags: Flags,
    /// The `--attrs full` attributes; `None` in a basic scan.
    pub full: Option<FullAttrs>,
}

/// A volume the walk met: the root's, and one per mount it crossed or
/// stopped at (a `scan_volumes` row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    /// Device id, as in [`Entry::dev`].
    pub dev: u64,
    /// Mount id, as in [`Entry::mnt_id`]: the mount's unique id on Linux
    /// 6.8 and later, its reusable id before, the device id on macOS.
    pub mnt_id: u64,
    /// Where the volume is mounted.
    pub mount_point: PathBuf,
    /// The filesystem type as the kernel names it, lower-cased (`apfs`,
    /// `ext4`, …).
    pub fs_type: String,
    /// The platform matrix's class of the filesystem type, which decides
    /// whether the walk enters it.
    pub class: VolumeClass,
    /// Mounted read-only.
    pub read_only: bool,
    /// Whether names differ by case alone; `None` where it cannot be told.
    /// For a volume the walk did not enter it comes only from the type and
    /// the mount options (Linux), or is `None` (macOS asks the volume).
    pub case_sensitive: Option<bool>,
    /// Whether names compare normalisation-insensitively (APFS, HFS+).
    pub normalization: Normalization,
    /// The mount options in `mount(8)`'s words (`rw`, `noatime`,
    /// `relatime`, …).
    pub options: Vec<String>,
    /// How reads move the volume's access times, from its mount options;
    /// `None` where the options were not read (a provider that reads no
    /// real filesystem).
    pub atime_updates: Option<AtimeUpdates>,
    /// The volume's size in bytes. For a volume the walk did not enter,
    /// what the platform has without asking a server or a kernel table:
    /// the kernel's cached sizes on macOS, `statvfs` of a local mount on
    /// Linux, and 0 for network and kernel mounts on both. 0 means the
    /// sizes were not read: a volume holds at least a block, and the index
    /// saves all three sizes as NULL then.
    pub total_bytes: u64,
    /// Bytes free for an unprivileged user, read as `total_bytes` is.
    pub free_bytes: u64,
    /// The bytes the filesystem counts as used, read as `total_bytes` is:
    /// its blocks less every free one, the blocks it holds back for root
    /// (which `free_bytes` leaves out) counted free, as `df` counts its
    /// used column (`f_blocks − f_bfree`). On APFS, whose volumes report
    /// their container's size and free space, the container's: its size
    /// less its free space. `None` where the sizes were not read
    /// (`total_bytes` 0), and from a provider that reads no real
    /// filesystem, which may still give a size and free space.
    pub used_bytes: Option<u64>,
    /// The space the volume shares with other volumes, named alike for
    /// each of them: on macOS its APFS container (`disk3`), whose volumes
    /// each report the container's size, free space and used bytes. `None`
    /// where the volume has its space to itself, or the platform does not
    /// tell. The walk reports each volume's sizes as it read them, at its
    /// own moment; a scan keeps one reading of a space, its first.
    pub space: Option<String>,
    /// Why the walk did not enter the volume; `None` when it did.
    pub reason: Option<Skip>,
    /// Where the volume stood in its `FSEvents` history when the walk
    /// started, for a later rescan to ask what changed since (macOS). `None`
    /// on Linux, for a volume the walk did not enter, for one `FSEvents`
    /// keeps no history of, and from [`walk_with`](crate::walk_with), whose
    /// provider may read no real filesystem.
    pub fsevents: Option<FsEventsMark>,
}

/// A mount the system's mount table lists ([`Provider::mounts`](crate::Provider::mounts)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountPoint {
    /// Where the volume is mounted.
    pub path: PathBuf,
    /// The mounted filesystem's device, as the table gives it: on macOS the
    /// device its entries report ([`Entry::dev`]); on Linux the one its
    /// superblock has, which a btrfs subvolume's entries do not report.
    pub dev: u64,
}

/// A volume's place in its `FSEvents` history: the `scan_volumes` columns
/// `fsevents_uuid`, `fsevents_event_id` and `os_build`, which a rescan hands
/// back to [`fsevents::replay`](crate::fsevents::replay).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FsEventsMark {
    /// The UUID of the volume's `FSEvents` database
    /// (`FSEventsCopyUUIDForDevice`), upper-case and hyphenated; another
    /// UUID means another history, whose event ids say nothing of this one.
    pub uuid: String,
    /// The system's latest event id, sampled before the walk read the root
    /// (`FSEventsGetCurrentEventId`): every change after it has a larger id.
    pub event_id: u64,
    /// The build of the system that sampled it (`kern.osversion`, such as
    /// `25G332`): an upgrade can discard the history without changing the
    /// UUID.
    pub os_build: String,
}

impl VolumeInfo {
    /// Whether the walk entered the volume.
    #[must_use]
    pub fn entered(&self) -> bool {
        self.reason.is_none()
    }

    /// Whether the walk read the volume's sizes: a volume holds at least a
    /// block, so a size of 0 is one not read.
    #[must_use]
    pub fn sizes_read(&self) -> bool {
        self.total_bytes > 0
    }
}

/// How reads move a volume's access times, as its mount options say: what
/// `stale --atime` can conclude from a file's access time there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AtimeUpdates {
    /// Every read moves it (`strictatime`; on Linux, a mount with no
    /// access-time option).
    EveryRead,
    /// A read moves it when it is a day old or older, or not later than the
    /// modification or change time (Linux's `relatime`): it lags reads by
    /// under a day.
    Daily,
    /// Only the first read after a change moves it (macOS mounted without
    /// `strictatime` or `noatime`): a read moves an access time earlier
    /// than the modification time, so one not earlier says a read may have
    /// followed the change, and nothing of reads since.
    FirstRead,
    /// No read moves it (`noatime`, or a volume mounted read-only).
    Never,
}

impl AtimeUpdates {
    /// The value as the index and the envelope spell it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            AtimeUpdates::EveryRead => "every_read",
            AtimeUpdates::Daily => "daily",
            AtimeUpdates::FirstRead => "first_read",
            AtimeUpdates::Never => "never",
        }
    }

    /// The value [`AtimeUpdates::as_str`] spells `text`; `None` for any
    /// other text.
    #[must_use]
    pub fn named(text: &str) -> Option<AtimeUpdates> {
        [
            AtimeUpdates::EveryRead,
            AtimeUpdates::Daily,
            AtimeUpdates::FirstRead,
            AtimeUpdates::Never,
        ]
        .into_iter()
        .find(|v| v.as_str() == text)
    }
}

/// The platform matrix's classes of filesystem types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VolumeClass {
    /// ext4, XFS, btrfs, ZFS, F2FS, bcachefs, APFS: entered.
    Local,
    /// overlayfs: entered; inode numbers are not stable across layers, so
    /// hard links are not deduplicated.
    Overlay,
    /// tmpfs, ramfs, devtmpfs: entered and tagged memory-backed.
    Memory,
    /// NFS, SMB, FUSE, 9p, AFP, autofs: listed, entered only under
    /// `--include-network`.
    Network,
    /// proc, sysfs, cgroup and the other kernel pseudo-filesystems, and
    /// macOS's devfs: never entered.
    Kernel,
    /// exFAT, FAT, NTFS, HFS+: entered, with their per-type limits.
    Foreign,
    /// squashfs, ISO 9660, EROFS: entered, read-only.
    ReadOnlyImage,
}

impl VolumeClass {
    /// The class as the index and the envelope spell it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            VolumeClass::Local => "local",
            VolumeClass::Overlay => "overlay",
            VolumeClass::Memory => "memory",
            VolumeClass::Network => "network",
            VolumeClass::Kernel => "kernel",
            VolumeClass::Foreign => "foreign",
            VolumeClass::ReadOnlyImage => "read_only_image",
        }
    }
}

/// How a volume compares names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Normalization {
    /// Bytes as given.
    None,
    /// NFC and NFD forms of a name are the same name (APFS, HFS+).
    Insensitive,
}

impl Normalization {
    /// The value as the index spells it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Normalization::None => "none",
            Normalization::Insensitive => "insensitive",
        }
    }
}

/// What a walk delivers to its sink, on the calling thread.
///
/// The first event is the root's entry. After that a directory's entries
/// arrive after the entry of the directory itself, and its `DirClosed`
/// arrives after its entries, so the sink always knows an entry's parent.
/// A directory the walk does not enter gets `Skipped`, then its `DirClosed`,
/// after its entry; for a later link of a folder with more than one hard
/// link ([`Skip::LaterLink`]) they can come after its parent's `DirClosed`,
/// once the walk knows which link it enters. One `Error` may come after its
/// directory's `DirClosed`: a subdirectory that could not be read for
/// `ELOOP`, `ENAMETOOLONG` or `EIO` is an error of its parent, known only
/// once the subdirectory is read; it arrives before the subdirectory's own
/// `DirClosed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanEvent {
    /// An entry.
    Entry(Entry),
    /// Every entry of `dir` has been delivered. `errno` is set when the
    /// directory could not be read; it then has no entries, or only those a
    /// streaming read delivered before it failed.
    DirClosed {
        /// The directory.
        dir: DirId,
        /// Why the directory could not be read.
        errno: Option<i32>,
    },
    /// Something disappeared between being listed and being read
    /// (`ENOENT`, `ESTALE`): the entry `name` that `dir` listed, which is not
    /// delivered; or, with no name, the directory `dir` itself, whose
    /// `DirClosed` follows, after no entries or only those a streaming read
    /// delivered before it vanished.
    Vanished {
        /// The directory.
        dir: DirId,
        /// The entry of `dir` that vanished; `None` when `dir` itself did.
        name: Option<NameRef>,
    },
    /// A volume the walk met.
    Volume(VolumeInfo),
    /// An entry that was listed but could not be read.
    Error(ScanError),
    /// `dir` was listed but not entered; its `DirClosed` follows.
    Skipped {
        /// The directory.
        dir: DirId,
        /// Why it was not entered.
        reason: Skip,
        /// Whether `dir` is an automount point not yet triggered
        /// ([`Provider::untriggered_automount`](crate::Provider::untriggered_automount)),
        /// not entered for a mount's reason ([`Skip::Network`],
        /// [`Skip::OneFileSystem`], [`Skip::BindCycle`]). It has no volume of
        /// its own: no [`ScanEvent::Volume`] reports it.
        automount: bool,
    },
}

/// Why the walk listed a directory without entering it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Skip {
    /// macOS: a way into a directory of the Data volume that the scan
    /// reaches the other way. A scan of `/` lists the directories the
    /// firmlinks lead to below the volume's mount point and reads them
    /// through the firmlinks; a scan that enters the mount point and holds
    /// some firmlinks but not all (`/System`) lists those firmlinks.
    Firmlinked,
    /// The mount of a kernel pseudo-filesystem.
    Kernel,
    /// The mount of a network filesystem, without `--include-network`.
    Network,
    /// A mount other than the root's, under `-x`.
    OneFileSystem,
    /// A mount of a directory already on the path (a bind mount of an
    /// ancestor), which would loop.
    BindCycle,
    /// It matches `--exclude`, `--exclude-from` or `--ignore-from`.
    Excluded,
    /// A cache directory, under `--exclude-caches`.
    ExcludedCache,
    /// `~/Library/Containers` or `~/Library/Group Containers`, under
    /// `--skip-containers`.
    Containers,
    /// Another link of a folder with more than one hard link (HFS+, as
    /// Time Machine makes them), which the walk enters through its first
    /// link it would enter, in the order of the scan (pre-order, siblings
    /// by their names' bytes): the folder is read and counted once.
    LaterLink,
}

impl Skip {
    /// The reason as the index and the envelope spell it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Skip::Firmlinked => "firmlinked",
            Skip::Kernel => "kernel",
            Skip::Network => "network",
            Skip::OneFileSystem => "one_file_system",
            Skip::BindCycle => "bind_cycle",
            Skip::Excluded => "excluded",
            Skip::ExcludedCache => "excluded_cache",
            Skip::Containers => "skipped_containers",
            Skip::LaterLink => "later_link",
        }
    }
}
