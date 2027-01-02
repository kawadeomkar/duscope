//! Mounts: `/proc/self/mountinfo`, the platform matrix's class of each
//! filesystem type, and the volume holding a path.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read as _, Seek as _};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::statx;
use crate::platform::posix;
use crate::platform::posix::unlink::CheckedDir;
use crate::{
    AtimeUpdates, DirHandle, Entry, Kind, MountPoint, NameRef, Normalization, VolumeClass,
    VolumeInfo,
};

/// One line of `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Mount {
    /// The mount id (the reusable one, `STATX_MNT_ID`).
    pub(super) id: u64,
    /// The mounted filesystem's device (`major:minor`), which every mount
    /// of one filesystem shares: its bind mounts, and a btrfs filesystem's
    /// subvolumes mounted on their own.
    pub(super) fs_dev: u64,
    /// Where it is mounted.
    pub(super) path: PathBuf,
    pub(super) fs_type: String,
    /// What is mounted: a device, or for ZFS the dataset (`pool/name`).
    pub(super) source: String,
    /// The per-mount options, then the superblock's.
    pub(super) options: Vec<String>,
}

/// The mounts in a `/proc/self/mountinfo` text: `id parent major:minor root
/// mount-point options [optional fields...] - fs-type source super-options`,
/// with spaces, tabs, newlines and backslashes in paths escaped as `\ooo`.
pub(super) fn parse_mountinfo(text: &[u8]) -> Vec<Mount> {
    text.split(|&b| b == b'\n')
        .filter_map(|line| {
            let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
            let id = std::str::from_utf8(fields.first()?).ok()?.parse().ok()?;
            let (major, minor) = std::str::from_utf8(fields.get(2)?).ok()?.split_once(':')?;
            let fs_dev = libc::makedev(major.parse().ok()?, minor.parse().ok()?);
            let path = PathBuf::from(OsStr::from_bytes(&unescape(fields.get(4)?)));
            let dash = fields.iter().position(|&f| f == b"-")?;
            let fs_type = String::from_utf8_lossy(fields.get(dash + 1)?).into_owned();
            let source = fields
                .get(dash + 2)
                .map(|s| String::from_utf8_lossy(&unescape(s)).into_owned())
                .unwrap_or_default();
            let mut options = split_options(fields.get(5)?);
            options.extend(
                fields
                    .get(dash + 3)
                    .map(|o| split_options(o))
                    .unwrap_or_default(),
            );
            Some(Mount {
                id,
                fs_dev,
                path,
                fs_type,
                source,
                options,
            })
        })
        .collect()
}

fn split_options(field: &[u8]) -> Vec<String> {
    field
        .split(|&b| b == b',')
        .filter(|o| !o.is_empty())
        .map(|o| String::from_utf8_lossy(o).into_owned())
        .collect()
}

/// A mountinfo path with its `\ooo` escapes decoded.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let octal = field.get(i + 1..i + 4).and_then(|digits| {
            let digits = std::str::from_utf8(digits).ok()?;
            u8::from_str_radix(digits, 8).ok()
        });
        match (field[i], octal) {
            (b'\\', Some(byte)) => {
                out.push(byte);
                i += 4;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    out
}

/// The platform matrix's class of a Linux filesystem type. The kernel
/// list is ncdu's `--exclude-kernfs` set, by type rather than path.
pub(super) fn class(fs_type: &str) -> VolumeClass {
    match fs_type {
        "binfmt_misc" | "bpf" | "cgroup" | "cgroup2" | "debugfs" | "devpts" | "proc" | "pstore"
        | "securityfs" | "selinuxfs" | "sysfs" | "tracefs" => VolumeClass::Kernel,
        // FUSE on a block device (ntfs-3g, exfat-fuse) is a local disk.
        "fuseblk" => VolumeClass::Foreign,
        "cifs" | "smb3" | "smbfs" | "9p" | "virtiofs" | "afp" | "afpfs" | "autofs" | "ceph"
        | "lustre" | "gpfs" | "afs" | "openafs" | "beegfs" | "pvfs2" => VolumeClass::Network,
        t if t.starts_with("nfs") || t.starts_with("fuse") => VolumeClass::Network,
        "tmpfs" | "ramfs" | "devtmpfs" => VolumeClass::Memory,
        "overlay" => VolumeClass::Overlay,
        "exfat" | "vfat" | "msdos" | "fat" | "ntfs" | "ntfs3" | "hfs" | "hfsplus" => {
            VolumeClass::Foreign
        }
        "squashfs" | "iso9660" | "erofs" | "cramfs" | "udf" => VolumeClass::ReadOnlyImage,
        _ => VolumeClass::Local,
    }
}

/// How reads move the access times of a mount with `options` (the
/// mount's own words, then its superblock's): never on a read-only mount
/// or under `noatime`, at most daily under `relatime`, and on every read
/// otherwise, `strictatime` and a mount with no access-time word alike.
/// `lazytime` decides nothing: it delays writing an access time to the
/// disk, and `statx` reads the time a read set.
pub(super) fn atime_updates(options: &[String]) -> AtimeUpdates {
    let has = |option: &str| options.iter().any(|o| o == option);
    if has("ro") || has("noatime") {
        AtimeUpdates::Never
    } else if has("relatime") {
        AtimeUpdates::Daily
    } else {
        AtimeUpdates::EveryRead
    }
}

/// Whether names on a filesystem differ by case alone, from its type and
/// its mount options: not on exFAT, FAT and HFS, not on NTFS mounted with
/// `nocase`, not on a ZFS dataset whose options say `caseinsensitive`
/// (`casemixed` compares bytes on Linux); unknown for HFS+, whose HFSX
/// variant is case-sensitive, which only its volume header says; yes
/// elsewhere.
pub(super) fn case_sensitive(fs_type: &str, options: &[String]) -> Option<bool> {
    let has = |option: &str| options.iter().any(|o| o == option);
    match fs_type {
        "exfat" | "vfat" | "msdos" | "fat" | "hfs" => Some(false),
        "ntfs" | "ntfs3" => Some(!has("nocase")),
        "zfs" => Some(!has("caseinsensitive")),
        "hfsplus" => None,
        _ => Some(true),
    }
}

/// Whether `inner`, mounted inside `outer`, is another subvolume of the
/// filesystem `outer` is on: for btrfs, the same filesystem (its device)
/// with another subvolume (`subvolid`, or `subvol` where the kernel lists
/// no id); for ZFS, another dataset or snapshot of the same pool. A bind
/// mount of the same subvolume or dataset is not one.
pub(super) fn subvolume_of(outer: &Mount, inner: &Mount) -> bool {
    if outer.fs_type != inner.fs_type {
        return false;
    }
    match inner.fs_type.as_str() {
        "btrfs" => {
            fn subvolume(m: &Mount) -> Option<&str> {
                option(m, "subvolid").or_else(|| option(m, "subvol"))
            }
            outer.fs_dev == inner.fs_dev
                && matches!((subvolume(outer), subvolume(inner)), (Some(a), Some(b)) if a != b)
        }
        "zfs" => {
            let pool = |m: &Mount| m.source.split(['/', '@']).next().map(str::to_owned);
            pool(outer) == pool(inner) && outer.source != inner.source
        }
        _ => false,
    }
}

/// The value of the mount option `key=value` of `mount`.
fn option<'m>(mount: &'m Mount, key: &str) -> Option<&'m str> {
    mount
        .options
        .iter()
        .find_map(|o| o.strip_prefix(key)?.strip_prefix('='))
}

/// The mount table one provider reads from `/proc/self/mountinfo`, for one
/// walk: read when first needed, and read again once the kernel marks a
/// change of it; and, as for a mount seen before its mark, when a lookup
/// misses or finds a mount at another place than asked, since a freed mount
/// id is handed to the next mount at once, and when a lookup by path finds a
/// mount of another device than the file's ([`Table::mount_of`]).
#[derive(Debug, Default)]
pub(in crate::platform) struct Mounts {
    table: Mutex<Listed>,
    /// The walk root as given and its real path, for matching paths
    /// against mount points.
    root: Mutex<Option<(PathBuf, PathBuf)>>,
}

/// A provider's mount table, and the file it is read through, open from the
/// first lookup until the provider is dropped.
#[derive(Debug, Default)]
struct Listed {
    table: Table,
    /// `None` only while nothing has been read.
    file: Option<MountInfo>,
}

/// The mount table as last read, and the devices lookups by path met that
/// it does not give.
#[derive(Debug, Default)]
struct Table {
    mounts: Vec<Mount>,
    /// The devices a lookup by path met, each with the id of the mount it
    /// found, where that mount is of another device in the table read again
    /// too: a btrfs subvolume's (its device is not its filesystem's, which
    /// the table lists), an overlay's file's from a layer. The table is not
    /// read again for them.
    unlisted: HashSet<(u64, u64)>,
    /// Whether the system's table changed since `mounts` was read.
    stale: bool,
}

/// The mount of `mounts` holding `real`: the one of id `mnt_id` where there
/// is one, else the longest mount point `real` starts with; with `at_point`,
/// only one mounted at `real`.
fn holding<'m>(
    mounts: &'m [Mount],
    real: &Path,
    mnt_id: Option<u64>,
    at_point: bool,
) -> Option<&'m Mount> {
    let found = match mnt_id {
        Some(id) => mounts.iter().find(|m| m.id == id),
        None => mounts
            .iter()
            .filter(|m| real.starts_with(&m.path))
            .max_by_key(|m| m.path.as_os_str().len()),
    };
    found.filter(|m| !at_point || m.path == real)
}

impl Table {
    /// The mount holding `real`: by `mnt_id` (the reusable id, as
    /// `STATX_MNT_ID` gives it) when there is one, else by the longest
    /// mount point the real path `real` starts with. With `at_point`, the
    /// mount must be mounted at `real`. `read_table` reads the table again
    /// where the one held finds no mount, and where a lookup by path finds
    /// a mount of another device than `dev`, the device of the file at
    /// `real` where the caller knows it: such a lookup cannot miss, since
    /// `/` starts every path, so a filesystem mounted since the table was
    /// read would take the mount around it. A device the table read again
    /// still does not give there is not read again for there.
    ///
    /// A table from before a change is read again before it answers. Where
    /// that fails, it answers for a mount at `real` itself, on `dev`, alone.
    fn mount_of(
        &mut self,
        real: &Path,
        mnt_id: Option<u64>,
        at_point: bool,
        dev: Option<u64>,
        read_table: impl FnOnce() -> io::Result<Vec<Mount>>,
    ) -> io::Result<Mount> {
        let find = |mounts: &[Mount]| holding(mounts, real, mnt_id, at_point).cloned();
        // The file's device, where a lookup by path found a mount of another.
        let other_device =
            |found: &Mount| dev.filter(|&dev| mnt_id.is_none() && dev != found.fs_dev);
        if !self.stale
            && let Some(found) = find(&self.mounts)
            && other_device(&found).is_none_or(|dev| self.unlisted.contains(&(dev, found.id)))
        {
            return Ok(found);
        }
        self.mounts = match read_table() {
            Ok(mounts) => mounts,
            Err(error) => {
                return find(&self.mounts)
                    .filter(|m| m.path == real && dev == Some(m.fs_dev))
                    .ok_or(error);
            }
        };
        self.stale = false;
        let found = find(&self.mounts)
            .or_else(|| {
                (at_point && mnt_id.is_some())
                    .then(|| self.mounts.iter().find(|m| Some(m.id) == mnt_id).cloned())
                    .flatten()
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no mount holds the path"))?;
        if let Some(dev) = other_device(&found) {
            self.unlisted.insert((dev, found.id));
        }
        Ok(found)
    }
}

impl Mounts {
    /// The mount holding `real` ([`Table::mount_of`]), from the table this
    /// provider read, read again from `/proc/self/mountinfo` where it does
    /// not answer or changed since: one `poll` of the file a lookup. The mark
    /// of a change is taken before the read, so a change during it is seen by
    /// the next lookup; where the file has no mark, the table held answers as
    /// far as it can. The devices it does not give (`unlisted`) are kept.
    fn lookup(
        &self,
        real: &Path,
        mnt_id: Option<u64>,
        at_point: bool,
        dev: Option<u64>,
    ) -> io::Result<Mount> {
        let mut listed = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let Listed { table, file } = &mut *listed;
        let file = match file {
            Some(file) => file,
            None => file.insert(MountInfo::open()?),
        };
        table.stale |= matches!(file.changed(), Ok(true));
        table.mount_of(real, mnt_id, at_point, dev, || file.read())
    }

    /// The real path of `name` in `dir`, open on `fd`: the walk root's real
    /// path, read once, joined with the names below it. A directory reached
    /// through a link followed under `--follow-symlinks` has its resolved
    /// path already. In a checked walk (one whose root is held: a scan from a
    /// shell of any root but `/`, an MCP tool call's) nothing is resolved by
    /// path: the kernel's name for `fd`, the directory the walk holds open,
    /// joined with `name`.
    fn real(&self, dir: &DirHandle, fd: BorrowedFd<'_>, name: &[u8]) -> io::Result<PathBuf> {
        if dir.checked {
            return Ok(fd_path(fd)?.join(OsStr::from_bytes(name)));
        }
        let path = dir.path();
        let given = dir
            .ancestors()
            .last()
            .map_or_else(|| path.clone(), DirHandle::path);
        let Ok(below) = path.strip_prefix(&given) else {
            return Ok(path.join(OsStr::from_bytes(name)));
        };
        let mut root = self.root.lock().unwrap_or_else(PoisonError::into_inner);
        let real_root = match &*root {
            Some((cached, real)) if *cached == given => real.clone(),
            _ => {
                let real = fs::canonicalize(&given)?;
                *root = Some((given, real.clone()));
                real
            }
        };
        Ok(real_root.join(below).join(OsStr::from_bytes(name)))
    }

    /// Whether the mount root `name` in `dir`, open on `fd`, is another
    /// subvolume of the filesystem `dir` is on ([`subvolume_of`]): a btrfs
    /// subvolume or a ZFS dataset mounted on its own. Both mounts are found
    /// by path in the table, which the mount root's own `statx` cannot name
    /// (its unique mount id is not the one mountinfo lists); false where
    /// either is not found.
    pub(in crate::platform) fn subvolume_mount(
        &self,
        dir: &DirHandle,
        fd: BorrowedFd<'_>,
        name: &[u8],
    ) -> bool {
        let Ok(inner) = self.real(dir, fd, name) else {
            return false;
        };
        let Some(outer) = inner.parent() else {
            return false;
        };
        match (
            self.lookup(outer, None, false, None),
            self.lookup(&inner, None, true, None),
        ) {
            (Ok(outer), Ok(inner)) => outer.id != inner.id && subvolume_of(&outer, &inner),
            _ => false,
        }
    }

    /// The mount id of the mount holding `path`, by path, for kernels whose
    /// `statx` reports none (before 5.8) and for the fallback provider: a
    /// provider's root, read by path, and the target of a link the walk
    /// follows; a held root's comes from its descriptor. The mount found is
    /// checked against the device of the real path itself (a link's
    /// target's, where `path` is a link), read without triggering an
    /// automount ([`Table::mount_of`]). 0 when it cannot be found.
    pub(in crate::platform) fn mnt_id_of(&self, path: &Path) -> u64 {
        fs::canonicalize(path)
            .and_then(|real| {
                let dev = posix::c_path(&real)
                    .and_then(|c_real| statx::statx(None, &c_real, libc::STATX_TYPE))
                    .ok()
                    .map(|stx| libc::makedev(stx.stx_dev_major, stx.stx_dev_minor));
                self.lookup(&real, None, false, dev)
            })
            .map_or(0, |m| m.id)
    }

    /// Gives an entry of `dir`, open on `fd`, whose mount id `statx` did
    /// not report (before Linux 5.8, or read by `stat`) its mount's id. A
    /// directory is looked up by path ([`Mounts::real`]), so a bind mount on
    /// the same device is still a mount of its own, and checked against its
    /// own device, so a filesystem mounted on it since the table was read is
    /// the mount it is ([`Table::mount_of`]); any other entry on its
    /// directory's device takes its directory's.
    pub(in crate::platform) fn fill_mnt_id(
        &self,
        entry: &mut Entry,
        dir: &DirHandle,
        fd: BorrowedFd<'_>,
    ) {
        if entry.mnt_id != 0 {
            return;
        }
        entry.mnt_id = if entry.kind != Kind::Dir && entry.dev == dir.dev() {
            dir.mnt_id()
        } else {
            self.real(dir, fd, entry.name.as_bytes())
                .and_then(|real| self.lookup(&real, None, false, Some(entry.dev)))
                .map_or(dir.mnt_id(), |m| m.id)
        };
    }

    /// The volume mounted at `path` from its mountinfo line, the mounted
    /// filesystem asked nothing (`statx` with `AT_NO_AUTOMOUNT` and
    /// `AT_STATX_DONT_SYNC` reads only what the kernel holds); the sizes of
    /// a quiet class come from `statvfs`, else 0. `path` is the walk's
    /// path: under a root given with `..` or relatively it is not the
    /// mount point mountinfo lists, so the lookup by path misses and the
    /// table is read again, once per mount (the walk keeps each mount's
    /// answer). It is not resolved here, since resolving it would ask the
    /// mounted filesystem; the binary resolves the root before the walk.
    pub(in crate::platform) fn mount_info(&self, path: &Path) -> io::Result<VolumeInfo> {
        let c_path = posix::c_path(path)?;
        let stx = statx::statx(None, &c_path, libc::STATX_MNT_ID | libc::STATX_INO)?;
        let mnt_id = (stx.stx_mask & libc::STATX_MNT_ID != 0).then_some(stx.stx_mnt_id);
        let dev = libc::makedev(stx.stx_dev_major, stx.stx_dev_minor);
        let mount = self.lookup(path, mnt_id, true, Some(dev))?;
        // Sizes as macOS's mount table has them: read where that cannot
        // wait on a server or describe a kernel table, else 0.
        let quiet = !matches!(
            class(&mount.fs_type.to_lowercase()),
            VolumeClass::Network | VolumeClass::Kernel
        );
        let sizes = if quiet {
            sizes(&c_path).unwrap_or_default()
        } else {
            Sizes::default()
        };
        Ok(describe(dev, mount, sizes))
    }

    /// The volume holding `path`; sizes from `statvfs` ([`Sizes`]). The
    /// walk enters it, so an automount there is
    /// triggered and the mounted volume described. `mnt_id` is the reusable
    /// id mountinfo lists; the walk puts the entries' id in its place.
    pub(in crate::platform) fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        let c_path = posix::c_path(path)?;
        let stx = statx::statx_through(&c_path, statx::BASIC & !libc::STATX_MNT_ID_UNIQUE)?;
        let entry: Entry = statx::entry(NameRef::new(b""), &stx, crate::Attrs::Basic);
        let mnt_id = (stx.stx_mask & libc::STATX_MNT_ID != 0).then_some(stx.stx_mnt_id);
        let real = fs::canonicalize(path)?;
        let mount = self.lookup(&real, mnt_id, false, Some(entry.dev))?;
        Ok(describe(entry.dev, mount, sizes(&c_path)?))
    }
}

/// The mount table's file, kept open, by which the kernel says whether the
/// table changed (`proc(5)`): a trait, so that a test can stand in for the
/// kernel.
trait TableFile {
    /// Whether the table changed since the file was opened, or since this
    /// last said so: an answer of yes takes the mark away. An error where the
    /// file has no such mark.
    fn changed(&self) -> io::Result<bool>;

    /// The table, read whole, now.
    fn read(&self) -> io::Result<Vec<Mount>>;
}

/// `/proc/self/mountinfo`, open.
///
/// The kernel marks it changed for each mount made, moved or unmounted in
/// this process's mount namespace, and for a remount that goes through the
/// mount's own flags, as `mount(2)`'s does, from Linux 5.10, the oldest
/// supported. It does not for a filesystem's own options changed by
/// `fsconfig(2)` alone, nor for those of a filesystem remounted through its
/// mount in another mount namespace, so a table held can give the options
/// from before.
#[derive(Debug)]
struct MountInfo(fs::File);

impl MountInfo {
    fn open() -> io::Result<MountInfo> {
        fs::File::open("/proc/self/mountinfo").map(MountInfo)
    }
}

impl TableFile for MountInfo {
    /// Asks `poll` for the mark (`POLLPRI`, which comes with `POLLERR`), and
    /// whether the file can be written, which the kernel says of every file
    /// that has no answer of its own to `poll`, and never of this one.
    fn changed(&self) -> io::Result<bool> {
        let mut ready = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLPRI | libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `ready` is one valid pollfd that lives through the call,
        // its descriptor open for the borrow of `self`; a timeout of 0 never
        // waits.
        while unsafe { libc::poll(&raw mut ready, 1, 0) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        if ready.revents & (libc::POLLOUT | libc::POLLNVAL) != 0 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(ready.revents != 0)
    }

    fn read(&self) -> io::Result<Vec<Mount>> {
        #[cfg(test)]
        TABLE_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut text = Vec::new();
        (&self.0).rewind()?;
        (&self.0).read_to_end(&mut text)?;
        Ok(parse_mountinfo(&text))
    }
}

/// The most times one lookup reads the table: once more where the table
/// changed during the first read, which takes several calls.
const READS: usize = 2;

/// A mount table as last read, and the file it was read through, kept open.
#[derive(Debug)]
struct Kept<F> {
    /// Empty where no read of the table is known to be current.
    mounts: Vec<Mount>,
    file: Option<F>,
    /// The changes of the table seen: each mark the file gave, and each open
    /// of it, since what changed before one is not known.
    changes: u64,
}

impl<F: TableFile> Kept<F> {
    const fn new() -> Kept<F> {
        Kept {
            mounts: Vec::new(),
            file: None,
            changes: 0,
        }
    }

    /// The table's file, which `open` opens, as a change of the table.
    fn opened(&mut self, open: impl Fn() -> io::Result<F>) -> io::Result<F> {
        self.changes += 1;
        open()
    }

    /// Whether `file` gives the mark of a change, which is then counted.
    fn changed(&mut self, file: &F) -> io::Result<bool> {
        let changed = file.changed()?;
        self.changes += u64::from(changed);
        Ok(changed)
    }

    /// The changes of the table seen until now: as many as at an earlier call
    /// where nothing was mounted or unmounted in between. `None` where the
    /// file cannot say. Nothing is read; a table held that changed is dropped
    /// with the mark, as [`Kept::mount`] drops it.
    fn changes(&mut self, open: impl Fn() -> io::Result<F>) -> Option<u64> {
        let file = match self.file.take() {
            Some(file) => file,
            None => self.opened(open).ok()?,
        };
        if self.changed(&file).ok()? {
            self.mounts.clear();
        }
        self.file = Some(file);
        Some(self.changes)
    }

    /// The mount `find` gives: of the table held where nothing changed since
    /// it was read, else of one read now; of one read now too where the table
    /// held does not give it, as for a mount seen the moment before the
    /// kernel marks it, or gives it where `here` says the caller does not see
    /// it: the kernel does not mark the rename of a directory above a mount.
    /// What a read now gives is the answer, wherever that puts the mount.
    /// `open` opens the table's file.
    ///
    /// A mount's id, read before this call, finds it though the kernel hands
    /// the ids of unmounted mounts on: it does so after the unmount, which it
    /// marks, so the mark is there before the id is another mount's.
    ///
    /// The kernel gives the mark once. This call drops the table held as it
    /// takes the mark, before it reads, and its callers share the table under
    /// one lock, so nobody finds the mark gone and the old table still there:
    /// no other thread, nor a later call where the read failed. The table is
    /// held again only once a poll after the read says that it did not change
    /// meanwhile. One that changed during each of [`READS`] reads, or whose
    /// file has no mark, answers this call alone.
    fn mount(
        &mut self,
        open: impl Fn() -> io::Result<F>,
        find: impl Fn(&[Mount]) -> Option<&Mount>,
        here: impl Fn(&Mount) -> bool,
    ) -> io::Result<Mount> {
        let file = self.file.take();
        let current = file
            .as_ref()
            .is_some_and(|f| matches!(self.changed(f), Ok(false)));
        if current && let Some(found) = find(&self.mounts).filter(|m| here(m)) {
            self.file = file;
            return Ok(found.clone());
        }
        self.mounts.clear();
        let file = file.map_or_else(|| self.opened(open), Ok)?;
        let missing = || io::Error::new(io::ErrorKind::NotFound, "no mount holds the path");
        let mut found = None;
        for _ in 0..READS {
            let mounts = file.read()?;
            found = find(&mounts).cloned();
            match self.changed(&file) {
                Ok(true) => {}
                Ok(false) => {
                    (self.mounts, self.file) = (mounts, Some(file));
                    return found.ok_or_else(missing);
                }
                Err(_) => return found.ok_or_else(missing),
            }
        }
        self.file = Some(file);
        found.ok_or_else(missing)
    }
}

/// The mount table of one checked walk, which its reads of volumes through
/// descriptors share: read at the first of them, its root's, and again where
/// a mount changed since, or is at another path ([`Kept::mount`]). Any walk
/// asks it how often the table changed ([`WalkTable::changes`]).
#[derive(Debug)]
pub(super) struct WalkTable(Mutex<Kept<MountInfo>>);

impl Default for WalkTable {
    fn default() -> WalkTable {
        WalkTable(Mutex::new(Kept::new()))
    }
}

impl WalkTable {
    /// How often the system's mount table changed, as far as this walk saw
    /// ([`Kept::changes`]): one `poll` of the table's file, which a walk that
    /// reads its volumes by path opens for this alone.
    pub(super) fn changes(&self) -> Option<u64> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .changes(MountInfo::open)
    }

    /// The mount of the directory `stx` describes, read through a
    /// descriptor: by the reusable id `statx` gives, or on a kernel before
    /// 5.8 that gives none by `real`, its real path, and with `at_point` only
    /// one mounted there. A table read before answers by an id only with a
    /// mount at the directory's path now: mounted there with `at_point`, a
    /// mount's root met by its name, else there or above it.
    fn mount(
        &self,
        stx: &libc::statx,
        at_point: bool,
        real: impl FnOnce() -> io::Result<PathBuf>,
    ) -> io::Result<Mount> {
        let mnt_id = (stx.stx_mask & libc::STATX_MNT_ID != 0).then_some(stx.stx_mnt_id);
        let real = match mnt_id {
            // Where it cannot be read, as a path longer than a page, it is no
            // mount's, and the table is read again.
            Some(_) => real().unwrap_or_default(),
            None => real()?,
        };
        // The kernel's name for a mount's root whose own directory was
        // removed (a bind mount's source) ends so; the table's does not.
        let removed = real.as_os_str().as_bytes().strip_suffix(b" (deleted)");
        let here = |m: &Mount| {
            if at_point {
                return m.path == real;
            }
            real.starts_with(&m.path) || removed == Some(m.path.as_os_str().as_bytes())
        };
        let only_there = at_point && mnt_id.is_none();
        self.0.lock().unwrap_or_else(PoisonError::into_inner).mount(
            MountInfo::open,
            |mounts| holding(mounts, &real, mnt_id, only_there),
            here,
        )
    }

    /// The volume holding the file open on `fd`, read through it: `statx` of
    /// the descriptor for its device and mount id, the mount table's line of
    /// that id (by the descriptor's own path, from `/proc/self/fd`, on a
    /// kernel before 5.8 that gives none), and `fstatvfs` for its sizes. What
    /// [`Mounts::volume`] reads of a path, of the object the descriptor
    /// holds, whatever its path leads to now.
    pub(super) fn volume_of_fd(&self, fd: BorrowedFd<'_>) -> io::Result<VolumeInfo> {
        let stx = statx::statx_fd(fd, statx::BASIC & !libc::STATX_MNT_ID_UNIQUE)?;
        let mount = self.mount(&stx, false, || fd_path(fd))?;
        let sizes = fd_sizes(fd)?;
        Ok(describe(
            libc::makedev(stx.stx_dev_major, stx.stx_dev_minor),
            mount,
            sizes,
        ))
    }

    /// The volume mounted at `name` in the directory open on `parent`, as
    /// [`Mounts::mount_info`] reads one at a path, through descriptors: the
    /// entry's mount id from `statx` relative to `parent`, without triggering
    /// an automount, the mount table's line of that id, and for a quiet class
    /// the sizes from `fstatvfs` of a descriptor of the entry opened as a
    /// path only.
    pub(super) fn mount_info_at(
        &self,
        parent: BorrowedFd<'_>,
        name: &NameRef,
    ) -> io::Result<VolumeInfo> {
        let stx = statx::statx_at(parent, name, libc::STATX_MNT_ID | libc::STATX_INO)?;
        let mount = self.mount(&stx, true, || {
            Ok(fd_path(parent)?.join(OsStr::from_bytes(name.as_bytes())))
        })?;
        let quiet = !matches!(
            class(&mount.fs_type.to_lowercase()),
            VolumeClass::Network | VolumeClass::Kernel
        );
        let sizes = if quiet {
            posix::with_c_name(name.as_bytes(), |c_name| {
                posix::open_with(
                    Some(parent),
                    c_name,
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            })
            .and_then(|fd| fd_sizes(fd.as_fd()))
            .unwrap_or_default()
        } else {
            Sizes::default()
        };
        Ok(describe(
            libc::makedev(stx.stx_dev_major, stx.stx_dev_minor),
            mount,
            sizes,
        ))
    }
}

/// How often this process has read the mount table for a lookup.
#[cfg(test)]
pub(super) static TABLE_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// [`WalkTable::volume_of_fd`], from a table read for it alone.
#[cfg(test)]
pub(super) fn volume_of_fd(fd: BorrowedFd<'_>) -> io::Result<VolumeInfo> {
    WalkTable::default().volume_of_fd(fd)
}

/// [`WalkTable::mount_info_at`], from a table read for it alone.
#[cfg(test)]
pub(super) fn mount_info_at(parent: BorrowedFd<'_>, name: &NameRef) -> io::Result<VolumeInfo> {
    WalkTable::default().mount_info_at(parent, name)
}

/// The options of the mount holding the file open on `fd` (the per-mount
/// ones, then the superblock's), from the mount table's line of its mount:
/// by the id `statx` gives (the reusable one, as the table lists it), or by
/// the descriptor's own path on a kernel before 5.8 that gives none.
pub(in crate::platform) fn options_of_fd(fd: BorrowedFd<'_>) -> io::Result<Vec<String>> {
    let stx = statx::statx_fd(fd, libc::STATX_MNT_ID)?;
    let mnt_id = (stx.stx_mask & libc::STATX_MNT_ID != 0).then_some(stx.stx_mnt_id);
    let real = match mnt_id {
        Some(_) => PathBuf::new(),
        None => fd_path(fd)?,
    };
    Ok(Mounts::default()
        .lookup(&real, mnt_id, false, None)?
        .options)
}

/// The path the kernel holds for the file open on `fd`, as `/proc` gives
/// it.
pub(in crate::platform) fn fd_path(fd: BorrowedFd<'_>) -> io::Result<PathBuf> {
    fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

/// [`sizes`] of the filesystem holding the file open on `fd`.
fn fd_sizes(fd: BorrowedFd<'_>) -> io::Result<Sizes> {
    Ok(vfs_sizes(&posix::fstatvfs(fd)?))
}

/// The mount point nearest `dir` at it or under it in this process's
/// mount table, read now: how `clean --permanent` tells a bind mount of
/// the same device under a directory where neither `statx` nor a file
/// handle can. `dir` is a real path, as the table's are.
///
/// # Errors
///
/// When the table cannot be read, or lists no mount holding `dir` (not a
/// table to trust).
pub(in crate::platform) fn mount_point_under(dir: &Path) -> io::Result<Option<PathBuf>> {
    nearest_under(&parse_mountinfo(&fs::read("/proc/self/mountinfo")?), dir)
}

/// Every mount in this process's mount table, read now: where it is
/// mounted, as the table spells it (real paths, as the walk's resolved root
/// is), and its filesystem's device ([`Mount::fs_dev`]). No mounted
/// filesystem is asked anything.
pub(in crate::platform) fn mount_table() -> io::Result<Vec<MountPoint>> {
    Ok(parse_mountinfo(&fs::read("/proc/self/mountinfo")?)
        .into_iter()
        .map(|mount| MountPoint {
            path: mount.path,
            dev: mount.fs_dev,
        })
        .collect())
}

/// Whether the entry at `path`, absolute and resolved, read as `meta`
/// without following a link, is a mount point to `clean`. A directory on
/// another device than its parent is one, as before: a mount, or a
/// btrfs subvolume, which `--permanent` never enters either. Otherwise the
/// entry is one when it is the root of a mount, or an automount point,
/// by what [`CheckedDir::mount_root`] reads through its directory's
/// descriptor (`statx`'s mount-root attribute, the two mount ids, the
/// mount table); where none of them answers, when its device is not its
/// directory's, as before. A non-directory's own device says nothing of a
/// mount: overlayfs reports a directory on the overlay's device and a file
/// on the device of the layer that holds it, unless `xino` maps them all
/// to the overlay's (the overlayfs documentation's "Inode properties").
/// `/`, which has no directory, is the caller's to judge.
pub(in crate::platform) fn mount_point(path: &Path, meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let other_device = crate::platform::other_device(parent, meta.dev());
    if meta.is_dir() && other_device {
        return true;
    }
    let root = CheckedDir::open(parent)
        .ok()
        .and_then(|dir| dir.mount_root(name));
    is_mount_point(meta.is_dir(), other_device, root)
}

/// [`mount_point`], for `name` in `dir`, read there as `stat`, with nothing
/// read by path: its device against the directory's, read through the
/// directory's descriptor when it was opened, and what
/// [`CheckedDir::mount_root`] reads through that descriptor. What a delete
/// plan judges an item by, from a shell or for an MCP tool call; it reads no
/// walk's mount table.
pub(in crate::platform) fn checked_mount_point(
    dir: &CheckedDir,
    name: &std::ffi::OsStr,
    stat: &crate::EntryStat,
) -> bool {
    let is_dir = stat.kind == crate::Kind::Dir;
    let other_device = stat.dev != dir.dev();
    if is_dir && other_device {
        return true;
    }
    is_mount_point(is_dir, other_device, dir.mount_root(name))
}

/// [`mount_point`]'s rule, for an entry that is a directory (`dir`) or not,
/// on another device than its directory or not, and the root of a mount by
/// what the system tells (`root`, `None` where nothing answers).
pub(super) fn is_mount_point(dir: bool, other_device: bool, root: Option<bool>) -> bool {
    (dir && other_device) || root.unwrap_or(other_device)
}

/// The mount point in `table` nearest `dir` at it or under it, comparing
/// whole components.
fn nearest_under(table: &[Mount], dir: &Path) -> io::Result<Option<PathBuf>> {
    if !table.iter().any(|m| dir.starts_with(&m.path)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the mount table lists no mount holding the directory",
        ));
    }
    Ok(table
        .iter()
        .filter(|m| m.path.starts_with(dir))
        .min_by_key(|m| m.path.components().count())
        .map(|m| m.path.clone()))
}

/// A filesystem's sizes from `statvfs`, in bytes: all of it, what an
/// unprivileged user can still write (`f_bavail`), and what it counts as
/// used (`f_blocks − f_bfree`), where the blocks it holds back for root
/// (ext2/3/4's reserve, 5 % of the volume by default, and ext4's reserved
/// clusters) count as free, as `df` counts them; all 0, and nothing used,
/// where they were not read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Sizes {
    total: u64,
    free: u64,
    used: Option<u64>,
}

/// The sizes of the filesystem holding `path`, from `statvfs`.
fn sizes(path: &std::ffi::CStr) -> io::Result<Sizes> {
    Ok(vfs_sizes(&posix::statvfs(path)?))
}

/// The sizes a `statvfs` record gives.
fn vfs_sizes(vfs: &libc::statvfs) -> Sizes {
    // The fields are 32-bit on 32-bit targets.
    #[allow(clippy::useless_conversion)]
    let (frsize, blocks, bfree, avail) = (
        u64::from(vfs.f_frsize),
        u64::from(vfs.f_blocks),
        u64::from(vfs.f_bfree),
        u64::from(vfs.f_bavail),
    );
    Sizes {
        total: blocks.saturating_mul(frsize),
        free: avail.saturating_mul(frsize),
        used: Some(blocks.saturating_sub(bfree).saturating_mul(frsize)),
    }
}

/// A volume record from a mount and its sizes.
fn describe(dev: u64, mount: Mount, sizes: Sizes) -> VolumeInfo {
    let fs_type = mount.fs_type.to_lowercase();
    VolumeInfo {
        dev,
        mnt_id: mount.id,
        mount_point: mount.path,
        class: class(&fs_type),
        read_only: mount.options.iter().any(|o| o == "ro"),
        case_sensitive: case_sensitive(&fs_type, &mount.options),
        normalization: if fs_type == "hfsplus" || fs_type == "hfs" {
            Normalization::Insensitive
        } else {
            Normalization::None
        },
        atime_updates: Some(atime_updates(&mount.options)),
        options: mount.options,
        fs_type,
        total_bytes: sizes.total,
        free_bytes: sizes.free,
        used_bytes: sizes.used,
        space: None,
        reason: None,
        fsevents: None,
    }
}

#[cfg(test)]
mod kept_tests;

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::fd::AsFd;
    use std::path::Path;

    use duscope_testkit::TestEnv;

    use super::{
        Mount, Mounts, Sizes, Table, atime_updates, case_sensitive, describe, is_mount_point,
        nearest_under, parse_mountinfo, subvolume_of, vfs_sizes,
    };
    use crate::DirHandle;

    #[test]
    fn p5_sec_07_a_checked_walk_takes_a_real_path_from_the_directory_it_holds() {
        // A held walk's directory, its path swapped for a link once held: the
        // mount lookups of its entries (a kernel before 5.8, a subvolume's
        // mount) start from the directory held, not from the path.
        let env = TestEnv::new();
        let base = env.tmp_dir().canonicalize().unwrap();
        std::fs::create_dir_all(base.join("tree")).unwrap();
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        let held = std::fs::File::open(base.join("tree")).unwrap();
        std::fs::rename(base.join("tree"), base.join("tree.d")).unwrap();
        std::os::unix::fs::symlink(base.join("elsewhere"), base.join("tree")).unwrap();
        let mut dir = DirHandle::detached(base.join("tree"), 0);
        dir.checked = true;
        let mounts = Mounts::default();
        assert_eq!(
            mounts.real(&dir, held.as_fd(), b"x").unwrap(),
            base.join("tree.d/x")
        );
        // A walk from a shell resolves its root's path, as it always has.
        dir.checked = false;
        assert_eq!(
            mounts.real(&dir, held.as_fd(), b"x").unwrap(),
            base.join("elsewhere/x")
        );
    }

    /// The mounts of a pool `tank` (its root dataset, a child, a snapshot
    /// mounted under `.zfs`, and a bind mount of the child), a second pool,
    /// and a btrfs filesystem with a subvolume mounted on its own, as
    /// ZFS and btrfs list them.
    const TABLE: &[u8] = b"\
29 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw\n\
40 29 0:50 / /tank rw,noatime shared:20 - zfs tank rw,xattr,noacl,casesensitive\n\
41 40 0:51 / /tank/home rw,noatime shared:21 - zfs tank/home rw,xattr,noacl,caseinsensitive\n\
42 41 0:52 / /tank/home/.zfs/snapshot/daily rw,relatime shared:22 - zfs tank/home@daily ro,xattr,noacl,casesensitive\n\
43 29 0:51 / /srv/home rw,noatime shared:21 - zfs tank/home rw,xattr,noacl,caseinsensitive\n\
44 40 0:53 / /tank/other rw,noatime shared:23 - zfs other rw,xattr,noacl,casemixed\n\
50 29 0:42 / /data rw,relatime shared:30 - btrfs /dev/loop0 rw,space_cache=v2,subvolid=5,subvol=/\n\
51 50 0:42 /sub /data/mnt rw,relatime shared:31 - btrfs /dev/loop0 rw,space_cache=v2,subvolid=256,subvol=/sub\n\
52 50 0:42 /dir /data/bound rw,relatime shared:30 - btrfs /dev/loop0 rw,space_cache=v2,subvolid=5,subvol=/\n\
53 50 0:61 / /data/other rw,relatime shared:32 - btrfs /dev/loop1 rw,space_cache=v2,subvolid=256,subvol=/sub\n";

    fn mount(table: &[Mount], path: &str) -> Mount {
        table
            .iter()
            .find(|m| m.path == Path::new(path))
            .unwrap()
            .clone()
    }

    #[test]
    fn p5_walk_02_mountinfo_names_the_filesystem_and_its_source() {
        let table = parse_mountinfo(TABLE);
        assert_eq!(table.len(), 10);
        let home = mount(&table, "/tank/home");
        assert_eq!(
            (home.id, home.fs_dev, home.source.as_str()),
            (41, libc::makedev(0, 51), "tank/home")
        );
        let sub = mount(&table, "/data/mnt");
        assert_eq!(
            (sub.fs_dev, sub.source.as_str()),
            (libc::makedev(0, 42), "/dev/loop0")
        );
        assert!(sub.options.iter().any(|o| o == "subvolid=256"));
    }

    #[test]
    fn p5_walk_02_zfs_datasets_of_one_pool_are_subvolumes() {
        let table = parse_mountinfo(TABLE);
        let at = |path| mount(&table, path);
        // A child dataset and a snapshot of the same pool.
        assert!(subvolume_of(&at("/tank"), &at("/tank/home")));
        assert!(subvolume_of(
            &at("/tank/home"),
            &at("/tank/home/.zfs/snapshot/daily")
        ));
        // Another pool's dataset, and a pool entered from ext4, are mounts.
        assert!(!subvolume_of(&at("/tank"), &at("/tank/other")));
        assert!(!subvolume_of(&at("/"), &at("/tank")));
        // The same dataset mounted twice is not another dataset.
        assert!(!subvolume_of(&at("/tank/home"), &at("/srv/home")));
    }

    #[test]
    fn p5_walk_02_a_btrfs_subvolume_mounted_on_its_own_is_a_subvolume() {
        let table = parse_mountinfo(TABLE);
        let at = |path| mount(&table, path);
        assert!(subvolume_of(&at("/data"), &at("/data/mnt")));
        // A bind mount inside the same subvolume, and another filesystem's
        // subvolume, are mounts.
        assert!(!subvolume_of(&at("/data"), &at("/data/bound")));
        assert!(!subvolume_of(&at("/data"), &at("/data/other")));
        assert!(!subvolume_of(&at("/"), &at("/data")));
        // Where the kernel lists no subvolume id, the subvolume's path.
        let mut outer = at("/data");
        let mut inner = at("/data/mnt");
        for m in [&mut outer, &mut inner] {
            m.options.retain(|o| !o.starts_with("subvolid="));
        }
        assert!(subvolume_of(&outer, &inner));
    }

    #[test]
    fn p5_core_03_the_mount_table_names_a_mount_point_at_or_under_a_directory() {
        let table = parse_mountinfo(TABLE);
        let under = |dir: &str| nearest_under(&table, Path::new(dir)).unwrap();
        // The directory itself, and the nearest of several under it.
        assert_eq!(under("/data/mnt"), Some("/data/mnt".into()));
        assert_eq!(under("/tank"), Some("/tank".into()));
        assert_eq!(under("/srv"), Some("/srv/home".into()));
        assert_eq!(
            under("/tank/home/.zfs"),
            Some("/tank/home/.zfs/snapshot/daily".into())
        );
        // Whole components: /tank/ho is not above /tank/home.
        assert_eq!(under("/tank/ho"), None);
        assert_eq!(under("/data/bound/dir"), None);
        assert_eq!(under("/home/u"), None);
        // A table without a mount holding the directory is not trusted.
        assert!(nearest_under(&[], Path::new("/home/u")).is_err());
        let data_only: Vec<Mount> = table
            .into_iter()
            .filter(|m| m.path == Path::new("/data"))
            .collect();
        assert!(nearest_under(&data_only, Path::new("/home/u")).is_err());
    }

    #[test]
    fn p5_walk_13_linux_a_lookup_by_path_reads_the_table_again_for_a_device_it_does_not_give() {
        // The table as a walk first reads it, then with a tmpfs mounted on
        // /data/new since: a lookup by path finds /data for it, whose device
        // is not the tmpfs's.
        let before = parse_mountinfo(TABLE);
        let mut after = before.clone();
        after.extend(parse_mountinfo(
            b"60 50 0:70 / /data/new rw,relatime shared:40 - tmpfs tmpfs rw\n",
        ));
        let reads = std::cell::Cell::new(0);
        let lookup = |table: &mut Table, path: &str, dev: Option<u64>, now: &[Mount]| {
            let read = || {
                reads.set(reads.get() + 1);
                Ok(now.to_vec())
            };
            table
                .mount_of(Path::new(path), None, false, dev, read)
                .unwrap()
                .id
        };
        let (data, tmpfs, subvolume) = (
            libc::makedev(0, 42),
            libc::makedev(0, 70),
            libc::makedev(0, 99),
        );
        let mut table = Table::default();
        assert_eq!(lookup(&mut table, "/data/dir", Some(data), &before), 50);
        assert_eq!(reads.get(), 1);
        // Mounted since the table was read: read again, and found.
        assert_eq!(lookup(&mut table, "/data/new", Some(tmpfs), &after), 60);
        assert_eq!(reads.get(), 2);
        assert_eq!(lookup(&mut table, "/data/new/dir", Some(tmpfs), &after), 60);
        assert_eq!(reads.get(), 2);
        // A device the table read again still does not give at the mount
        // found (a btrfs subvolume's, not its filesystem's): read again once
        // for it at that mount, and at another mount once more.
        for path in ["/data/sub", "/data/sub/dir", "/data/sub/dir/deeper"] {
            assert_eq!(lookup(&mut table, path, Some(subvolume), &after), 50);
        }
        assert_eq!(reads.get(), 3);
        assert_eq!(
            lookup(&mut table, "/data/new/sub", Some(subvolume), &after),
            60
        );
        assert_eq!(
            lookup(&mut table, "/data/new/sub/dir", Some(subvolume), &after),
            60
        );
        assert_eq!(reads.get(), 4);
        // Where the first read finds another device, it is not read twice.
        let mut first = Table::default();
        assert_eq!(lookup(&mut first, "/data/sub", Some(subvolume), &after), 50);
        assert_eq!(
            lookup(&mut first, "/data/sub/dir", Some(subvolume), &after),
            50
        );
        assert_eq!(reads.get(), 5);
        // Without a device, or by mount id, a table that answers is kept.
        let mut kept = Table::default();
        assert_eq!(lookup(&mut kept, "/data/dir", None, &before), 50);
        assert_eq!(lookup(&mut kept, "/data/new", None, &after), 50);
        let by_id = kept
            .mount_of(Path::new("/data/new"), Some(50), false, Some(tmpfs), || {
                reads.set(reads.get() + 1);
                Ok(after.clone())
            })
            .unwrap();
        assert_eq!(by_id.id, 50);
        assert_eq!(reads.get(), 6);
    }

    #[test]
    fn p5_walk_21_a_table_changed_since_answers_for_a_mounts_own_place_until_it_is_read_again() {
        let before = parse_mountinfo(
            b"29 1 259:2 / / rw,relatime - ext4 /dev/sda1 rw\n\
              51 29 0:70 / /m rw,relatime - tmpfs tmpfs rw\n",
        );
        let after = parse_mountinfo(
            b"29 1 259:2 / / rw,relatime - ext4 /dev/sda1 rw\n\
              51 29 0:70 / /m rw,relatime - ramfs ramfs rw\n",
        );
        let (disk, own) = (libc::makedev(259, 2), libc::makedev(0, 70));
        let mut table = Table {
            mounts: before,
            stale: true,
            ..Table::default()
        };
        let mut look = |path: &str, id, dev, now: Option<&[Mount]>| {
            table
                .mount_of(Path::new(path), id, false, dev, || {
                    now.map(<[Mount]>::to_vec)
                        .ok_or_else(|| io::ErrorKind::OutOfMemory.into())
                })
                .map(|m| m.fs_type)
                .map_err(|e| e.kind())
        };
        // Twice: a read that failed leaves the change to be read.
        for _ in 0..2 {
            for id in [None, Some(51)] {
                assert_eq!(look("/m", id, Some(own), None).as_deref(), Ok("tmpfs"));
                // Another device there, or none known; a folder on the
                // mount; and one that was on the mount around it.
                for (path, dev) in [
                    ("/m", Some(disk)),
                    ("/m", None),
                    ("/m/dir", Some(own)),
                    ("/new", Some(disk)),
                ] {
                    let found = look(path, id, dev, None);
                    assert_eq!(found, Err(io::ErrorKind::OutOfMemory), "{path} {dev:?}");
                }
            }
        }
        let found = look("/m", Some(51), Some(own), Some(&after));
        assert_eq!(found.as_deref(), Ok("ramfs"));
        // Read since the change, it answers alone again.
        assert_eq!(
            look("/m/dir", None, Some(own), None).as_deref(),
            Ok("ramfs")
        );
    }

    #[test]
    fn p5_core_20_linux_the_mount_table_lists_every_mount_with_its_filesystem_device() {
        let table = super::mount_table().unwrap();
        let parsed = parse_mountinfo(&std::fs::read("/proc/self/mountinfo").unwrap());
        let root = |path: &Path| path == Path::new("/");
        let listed: Vec<u64> = table
            .iter()
            .filter(|m| root(&m.path))
            .map(|m| m.dev)
            .collect();
        let devs: Vec<u64> = parsed
            .iter()
            .filter(|m| root(&m.path))
            .map(|m| m.fs_dev)
            .collect();
        assert!(!listed.is_empty(), "{table:?}");
        assert_eq!(listed, devs);
        let env = TestEnv::new();
        let fresh = std::fs::canonicalize(env.tmp_dir()).unwrap();
        assert!(
            !table.iter().any(|m| m.path.starts_with(&fresh)),
            "{table:?}"
        );
    }

    #[test]
    fn p5_walk_02_case_comes_from_the_type_and_the_mount_options() {
        let table = parse_mountinfo(TABLE);
        let case = |path| {
            let m = mount(&table, path);
            case_sensitive(&m.fs_type, &m.options)
        };
        assert_eq!(case("/tank"), Some(true));
        assert_eq!(case("/tank/home"), Some(false), "caseinsensitive");
        assert_eq!(case("/tank/other"), Some(true), "casemixed");
        assert_eq!(case("/data"), Some(true));
        for foreign in ["exfat", "vfat", "msdos", "hfs"] {
            assert_eq!(case_sensitive(foreign, &[]), Some(false), "{foreign}");
        }
        assert_eq!(case_sensitive("ntfs3", &[]), Some(true));
        assert_eq!(case_sensitive("ntfs3", &["nocase".to_owned()]), Some(false));
        assert_eq!(case_sensitive("hfsplus", &[]), None, "HFSX is sensitive");
    }

    #[test]
    fn p5_core_21_each_volume_says_how_reads_move_its_access_times() {
        use crate::AtimeUpdates::{Daily, EveryRead, Never};
        // Each mount's own options, then its superblock's, as mountinfo
        // lists them: the kernel shows `strictatime` as no word at all.
        let table = parse_mountinfo(
            b"\
1 0 8:1 / / rw,relatime - ext4 /dev/sda1 rw\n\
2 1 8:2 / /strict rw,nosuid - ext4 /dev/sda2 rw\n\
3 1 8:3 / /noatime rw,noatime - ext4 /dev/sda3 rw\n\
4 1 8:4 / /ro ro,relatime - ext4 /dev/sda4 ro\n\
5 1 8:5 / /sb-ro rw,relatime - ext4 /dev/sda5 ro\n\
6 1 8:6 / /lazy rw,nosuid - ext4 /dev/sda6 rw,lazytime\n\
7 1 8:7 / /lazy-rel rw,relatime - ext4 /dev/sda7 rw,lazytime\n\
8 1 0:9 / /said rw,strictatime - tmpfs tmpfs rw\n",
        );
        let fact = |path| {
            let m = mount(&table, path);
            describe(1, m, Sizes::default()).atime_updates
        };
        assert_eq!(fact("/"), Some(Daily));
        assert_eq!(fact("/strict"), Some(EveryRead));
        assert_eq!(fact("/noatime"), Some(Never));
        assert_eq!(fact("/ro"), Some(Never), "read-only mount");
        assert_eq!(fact("/sb-ro"), Some(Never), "read-only superblock");
        // `lazytime` decides nothing alone.
        assert_eq!(fact("/lazy"), Some(EveryRead));
        assert_eq!(fact("/lazy-rel"), Some(Daily));
        assert_eq!(fact("/said"), Some(EveryRead));
        assert_eq!(atime_updates(&[]), EveryRead);
        // Every volume the provider reads carries it, as its options say.
        let env = TestEnv::new();
        let tmp = env.tmp_dir().canonicalize().unwrap();
        let provider = super::super::LinuxProvider::new();
        for path in [tmp.as_path(), Path::new("/")] {
            let volume = crate::Provider::volume(&provider, path).unwrap();
            assert_eq!(
                volume.atime_updates,
                Some(atime_updates(&volume.options)),
                "{volume:?}"
            );
            let listed =
                crate::Provider::mount_info(&provider, &volume.mount_point, volume.dev).unwrap();
            assert_eq!(listed.atime_updates, volume.atime_updates, "{listed:?}");
        }
    }

    /// P5-CORE-10: `clean`'s mount points, by what an entry is, whether its
    /// device is its directory's, and whether the system says it is the
    /// root of a mount (`None`: nothing answers).
    #[test]
    fn p5_core_10_a_file_on_another_device_is_a_mount_point_only_as_a_mount_root() {
        let cases = [
            // A file of an overlay without xino: its layer's device, no mount.
            ((false, true, Some(false)), false),
            // A file bound over another, from another filesystem or the same.
            ((false, true, Some(true)), true),
            ((false, false, Some(true)), true),
            ((false, false, Some(false)), false),
            // A file where nothing answers: its device decides, as before.
            ((false, true, None), true),
            ((false, false, None), false),
            // A directory on another device: a mount, or a btrfs subvolume.
            ((true, true, Some(false)), true),
            ((true, true, Some(true)), true),
            ((true, true, None), true),
            // A directory bound over another of the same device.
            ((true, false, Some(true)), true),
            ((true, false, Some(false)), false),
            ((true, false, None), false),
        ];
        for ((dir, other_device, root), expected) in cases {
            assert_eq!(
                is_mount_point(dir, other_device, root),
                expected,
                "directory {dir}, another device {other_device}, mount root {root:?}"
            );
        }
    }

    #[test]
    fn p5_walk_14_a_volume_counts_the_blocks_held_back_for_root_free() {
        // An ext4 volume's statvfs as the kernel gives it: 1,000 blocks of
        // 4 KiB, 400 free, of which 50 are held back for root (the reserve
        // and the reserved clusters), so a user can write 350.
        // SAFETY: statvfs is plain integers, for which all zeroes is a
        // valid value.
        let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
        vfs.f_frsize = 4096;
        vfs.f_bsize = 4096;
        vfs.f_blocks = 1_000;
        vfs.f_bfree = 400;
        vfs.f_bavail = 350;
        assert_eq!(
            vfs_sizes(&vfs),
            Sizes {
                total: 1_000 * 4096,
                free: 350 * 4096,
                used: Some(600 * 4096),
            }
        );
        // The fragment size, not the block size, is the unit.
        vfs.f_bsize = 1 << 20;
        assert_eq!(vfs_sizes(&vfs).used, Some(600 * 4096));
        // Sizes not read: nothing used.
        assert_eq!(Sizes::default().used, None);
        // A real filesystem's, read through a path: what it uses is at most
        // its size, and at least what a user cannot write of it.
        let env = TestEnv::new();
        let c_path = crate::platform::posix::c_path(&env.tmp_dir()).unwrap();
        let real = super::sizes(&c_path).unwrap();
        let used = real.used.unwrap();
        assert!(used <= real.total, "{real:?}");
        assert!(real.total - used >= real.free, "{real:?}");
    }
}
