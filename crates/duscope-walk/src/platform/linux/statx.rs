//! Reading entries with `statx(2)` relative to their directory's descriptor:
//! `AT_SYMLINK_NOFOLLOW | AT_STATX_DONT_SYNC` and the basic mask.

use std::ffi::CStr;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::raw::c_int;

use crate::platform::posix;
use crate::{Attrs, Boundary, DirId, Entry, Flags, FullAttrs, Kind, NameRef, Share, WalkOptions};

/// The basic mask: type, size, blocks, inode, links, both times, the mount
/// id (the unique one where the kernel has it, 6.8; the reusable one before,
/// 5.8) and the subvolume id (6.10). A kernel that does not know a bit
/// leaves it out of `stx_mask`.
pub(super) const BASIC: u32 = libc::STATX_TYPE
    | libc::STATX_SIZE
    | libc::STATX_BLOCKS
    | libc::STATX_INO
    | libc::STATX_NLINK
    | libc::STATX_MTIME
    | libc::STATX_CTIME
    | libc::STATX_MNT_ID
    | libc::STATX_MNT_ID_UNIQUE
    | libc::STATX_SUBVOL;

/// What `--attrs full` adds: access and creation times, mode, owner and
/// group, in the same call.
pub(super) const FULL: u32 =
    libc::STATX_ATIME | libc::STATX_BTIME | libc::STATX_MODE | libc::STATX_UID | libc::STATX_GID;

/// Never follow a final symlink, never trigger an automount; on NFS and
/// SMB, take the client's cached attributes instead of revalidating each
/// entry with the server.
const FLAGS: c_int = libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT | libc::AT_STATX_DONT_SYNC;

/// `statx(2)` of `name` relative to `dir` (`None`: the working directory),
/// leaving an automount untriggered.
pub(super) fn statx(
    dir: Option<BorrowedFd<'_>>,
    name: &CStr,
    mask: u32,
) -> io::Result<libc::statx> {
    statx_with(dir, name, mask, FLAGS)
}

/// `statx(2)` of `path`, triggering an automount there: for the walk root
/// and the volumes the walk enters, whose directories the walk opens, which
/// triggers it anyway.
pub(super) fn statx_through(path: &CStr, mask: u32) -> io::Result<libc::statx> {
    statx_with(None, path, mask, FLAGS & !libc::AT_NO_AUTOMOUNT)
}

/// `statx(2)` of the file open on `fd` itself (`AT_EMPTY_PATH`).
pub(super) fn statx_fd(fd: BorrowedFd<'_>, mask: u32) -> io::Result<libc::statx> {
    statx_with(Some(fd), c"", mask, FLAGS | libc::AT_EMPTY_PATH)
}

fn statx_with(
    dir: Option<BorrowedFd<'_>>,
    name: &CStr,
    mask: u32,
    flags: c_int,
) -> io::Result<libc::statx> {
    let at = dir.map_or(libc::AT_FDCWD, |fd| fd.as_raw_fd());
    let mut buf = MaybeUninit::<libc::statx>::uninit();
    loop {
        // The system call itself rather than libc's wrapper, which the musl
        // Rust links statically (the release builds) does not have.
        // SAFETY: `at` is AT_FDCWD or a descriptor open for the borrow,
        // `name` is NUL-terminated, and `buf` is writable for one statx;
        // the arguments are the system call's, in its order.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_statx,
                at,
                name.as_ptr(),
                flags,
                mask,
                buf.as_mut_ptr(),
            )
        };
        if rc == 0 {
            // SAFETY: statx succeeded, so it filled the struct.
            return Ok(unsafe { buf.assume_init() });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// `statx(2)` of `name` in the directory open on `dir`, with the name
/// passed from the stack.
pub(super) fn statx_at(dir: BorrowedFd<'_>, name: &NameRef, mask: u32) -> io::Result<libc::statx> {
    posix::with_c_name(name.as_bytes(), |c_name| statx(Some(dir), c_name, mask))
}

/// The subvolume of the directory open on `dir`, when the kernel and the
/// filesystem report one (6.10; btrfs and bcachefs).
pub(super) fn subvol_of(dir: BorrowedFd<'_>) -> Option<u64> {
    // The empty name with AT_EMPTY_PATH reads `dir` itself.
    let flags = libc::AT_EMPTY_PATH | libc::AT_STATX_DONT_SYNC;
    let stx = statx_with(Some(dir), c"", libc::STATX_SUBVOL, flags).ok()?;
    (stx.stx_mask & libc::STATX_SUBVOL != 0).then_some(stx.stx_subvol)
}

/// The mask for `opts`.
pub(super) fn mask(opts: &WalkOptions) -> u32 {
    match opts.attrs {
        Attrs::Basic => BASIC,
        Attrs::Full => BASIC | FULL,
    }
}

/// The kind of an `st_mode` / `stx_mode`.
fn kind(mode: u32) -> Kind {
    match mode & libc::S_IFMT {
        libc::S_IFDIR => Kind::Dir,
        libc::S_IFREG => Kind::File,
        libc::S_IFLNK => Kind::Symlink,
        libc::S_IFSOCK => Kind::Socket,
        libc::S_IFIFO => Kind::Fifo,
        libc::S_IFCHR => Kind::Char,
        libc::S_IFBLK => Kind::Block,
        _ => Kind::Unknown,
    }
}

/// The bytes allocated to an entry of `kind` with `blocks` 512-byte
/// blocks: devices, sockets and pipes hold none of their own.
fn allocated(kind: Kind, blocks: u64) -> u64 {
    match kind {
        Kind::Socket | Kind::Fifo | Kind::Char | Kind::Block => 0,
        _ => blocks.saturating_mul(512),
    }
}

/// Whether a non-directory with `nlink` links may share its blocks.
fn share(kind: Kind, nlink: u64) -> Share {
    if kind != Kind::Dir && nlink > 1 {
        Share::Hardlink
    } else {
        Share::None
    }
}

/// The entry a `statx` describes, with the `--attrs full` set under
/// `attrs`. A filesystem without creation times leaves `btime` empty.
pub(super) fn entry(name: NameRef, stx: &libc::statx, attrs: Attrs) -> Entry {
    let kind = kind(u32::from(stx.stx_mode));
    let set = |bit: c_int| stx.stx_attributes & u64::from(bit.cast_unsigned()) != 0;
    let attribute =
        |bit: c_int| stx.stx_attributes_mask & u64::from(bit.cast_unsigned()) != 0 && set(bit);
    let mut flags = Flags::empty();
    flags.set(Flags::COMPRESSED, attribute(libc::STATX_ATTR_COMPRESSED));
    let mount_root = attribute(libc::STATX_ATTR_MOUNT_ROOT);
    flags.set(Flags::MOUNT_ROOT, mount_root);
    // An automount point not yet triggered is a mount boundary too: what
    // lies beneath it is another filesystem. The kernel sets the attribute
    // from statx's first version (4.11), but vouches for it in the mask only
    // from 5.13 (5.10.36 in the 5.10 series); a kernel that does not know
    // the attribute never sets it. A set one is read whatever the mask says,
    // as the removal's statx reads it.
    let automount = set(libc::STATX_ATTR_AUTOMOUNT);
    let mnt_id = if stx.stx_mask & (libc::STATX_MNT_ID | libc::STATX_MNT_ID_UNIQUE) != 0 {
        stx.stx_mnt_id
    } else {
        0
    };
    Entry {
        name,
        parent: DirId::ROOT,
        dir: None,
        kind,
        apparent: stx.stx_size,
        allocated: allocated(kind, stx.stx_blocks),
        mtime_ns: ns(stx.stx_mtime),
        ctime_ns: ns(stx.stx_ctime),
        nlink: stx.stx_nlink,
        dev: libc::makedev(stx.stx_dev_major, stx.stx_dev_minor),
        ino: stx.stx_ino,
        mnt_id,
        share: share(kind, u64::from(stx.stx_nlink)),
        boundary: if mount_root || automount {
            Boundary::Mount
        } else {
            Boundary::None
        },
        flags,
        full: (attrs == Attrs::Full).then(|| FullAttrs {
            atime_ns: ns(stx.stx_atime),
            btime_ns: (stx.stx_mask & libc::STATX_BTIME != 0).then(|| ns(stx.stx_btime)),
            mode: u32::from(stx.stx_mode),
            uid: stx.stx_uid,
            gid: stx.stx_gid,
        }),
    }
}

/// Whether `entry`, read by [`entry`], is an automount point not yet
/// triggered: a [`Boundary::Mount`] that is no mount root. `AT_NO_AUTOMOUNT`
/// stops the read at the trigger, an inode its filesystem marks
/// `S_AUTOMOUNT` (an NFS submount or referral, debugfs's `tracing`),
/// which `statx` reports as `STATX_ATTR_AUTOMOUNT` with the
/// mount around it; a triggered one reads as the root of what was mounted
/// on it. The kernel sets the attribute from Linux 4.11, `statx`'s first
/// version, though it vouches for it in `stx_attributes_mask` only from
/// 5.13 (5.10.36 in the 5.10 series), and a kernel that does not know it
/// never sets it: [`entry`] reads a set one whatever the mask says, so a
/// point is found from 4.11. autofs marks its triggers on the dentry, not
/// the inode, so they carry no attribute: a direct map's is the root of an
/// `autofs` mount, classified as a network one.
pub(in crate::platform) fn untriggered_automount(entry: &Entry) -> bool {
    entry.boundary == Boundary::Mount && !entry.flags.contains(Flags::MOUNT_ROOT)
}

/// Whether `name`, a directory in the directory open on `dir`, is an
/// automount point not yet triggered: one `statx` that does not trigger it,
/// for its `STATX_ATTR_AUTOMOUNT`, read whatever the mask says, as
/// [`entry`] reads it. What the fallback provider asks of each directory it
/// lists, since `fstatat` reads a point as the plain directory it is until
/// something is mounted on it. False where `statx` fails or is refused (a
/// seccomp filter older than the call).
pub(in crate::platform) fn automount_point(dir: BorrowedFd<'_>, name: &NameRef) -> bool {
    let point = u64::from(libc::STATX_ATTR_AUTOMOUNT.cast_unsigned());
    statx_at(dir, name, libc::STATX_TYPE).is_ok_and(|stx| stx.stx_attributes & point != 0)
}

/// `stx` as Linux 5.4 to 5.7 answers it, for the tests of what those
/// kernels lack: no mount id of either kind (5.8, 6.8) and no subvolume
/// (6.10), no mark of a mount's root (5.8), and the automount mark set but
/// not vouched for in the mask (5.13).
#[cfg(test)]
pub(super) fn as_before_5_8(mut stx: libc::statx) -> libc::statx {
    let bit = |b: c_int| u64::from(b.cast_unsigned());
    stx.stx_mask &= !(libc::STATX_MNT_ID | libc::STATX_MNT_ID_UNIQUE | libc::STATX_SUBVOL);
    stx.stx_mnt_id = 0;
    stx.stx_attributes &= !bit(libc::STATX_ATTR_MOUNT_ROOT);
    stx.stx_attributes_mask &=
        !(bit(libc::STATX_ATTR_MOUNT_ROOT) | bit(libc::STATX_ATTR_AUTOMOUNT));
    stx
}

/// The entry an `lstat` describes: what `statx` reports, less the mount id,
/// the attribute flags and the creation time, which `stat` does not carry.
pub(in crate::platform) fn from_stat(name: NameRef, stat: &libc::stat, attrs: Attrs) -> Entry {
    let kind = kind(stat.st_mode);
    // `st_nlink` is 64-bit on x86_64 and 32-bit on aarch64.
    #[allow(clippy::useless_conversion)]
    let nlink = u64::from(stat.st_nlink);
    Entry {
        name,
        parent: DirId::ROOT,
        dir: None,
        kind,
        apparent: u64::try_from(stat.st_size).unwrap_or(0),
        allocated: allocated(kind, u64::try_from(stat.st_blocks).unwrap_or(0)),
        mtime_ns: time_ns(stat.st_mtime, stat.st_mtime_nsec),
        ctime_ns: time_ns(stat.st_ctime, stat.st_ctime_nsec),
        nlink: u32::try_from(nlink).unwrap_or(u32::MAX),
        dev: stat.st_dev,
        ino: stat.st_ino,
        mnt_id: 0,
        share: share(kind, nlink),
        boundary: Boundary::None,
        flags: Flags::empty(),
        full: (attrs == Attrs::Full).then(|| FullAttrs {
            atime_ns: time_ns(stat.st_atime, stat.st_atime_nsec),
            btime_ns: None,
            mode: stat.st_mode,
            uid: stat.st_uid,
            gid: stat.st_gid,
        }),
    }
}

/// A `statx` time as Unix nanoseconds, saturating at the ends of `i64`.
fn ns(time: libc::statx_timestamp) -> i64 {
    time_ns(time.tv_sec, i64::from(time.tv_nsec))
}

/// Seconds and nanoseconds as Unix nanoseconds, saturating at the ends of
/// `i64`.
fn time_ns(sec: i64, nsec: i64) -> i64 {
    let ns = i128::from(sec) * 1_000_000_000 + i128::from(nsec);
    i64::try_from(ns).unwrap_or(if ns < 0 { i64::MIN } else { i64::MAX })
}
