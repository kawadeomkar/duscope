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
    // A test's thread may answer as an older kernel ([`answer_as`]).
    #[cfg(test)]
    let kernel = KERNEL.with(std::cell::Cell::get);
    #[cfg(test)]
    let mask = mask & !kernel.unknown();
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
            let stx = unsafe { buf.assume_init() };
            #[cfg(test)]
            let stx = kernel.answer(stx);
            return Ok(stx);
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

/// The kernels from the floor, Linux 5.10, whose `statx` lacks something
/// the provider asks, by band: what a test has its thread's `statx` answer
/// as ([`answer_as`]), whatever kernel runs it. The call asks the running
/// kernel only what the band knows, as a kernel ignores a mask bit it does
/// not know, and the answer loses what the running kernel gives unasked.
/// Linux 5.4 to 5.9 are below the floor ([`as_before_5_8`] answers as 5.4 to
/// 5.7 do, for the tests of the code kept for them).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kernel {
    /// The running kernel, as it answers.
    Running,
    /// Linux 6.8 and 6.9: no subvolume id (`STATX_SUBVOL`, 6.10).
    Before6_10,
    /// Linux 5.10 to 6.7: no subvolume id, and only the mount id a later
    /// mount can be given (`STATX_MNT_ID`; `STATX_MNT_ID_UNIQUE` is 6.8's);
    /// and the automount mark not vouched for in the mask, as the first
    /// 5.10 releases answer (5.13 vouches for it, as later 5.10 ones do).
    Before6_8,
}

#[cfg(test)]
impl Kernel {
    /// Every band, the running kernel first.
    pub(super) const ALL: [Kernel; 3] = [Kernel::Running, Kernel::Before6_10, Kernel::Before6_8];

    /// The bits of a `statx` mask the band does not know.
    fn unknown(self) -> u32 {
        match self {
            Kernel::Running => 0,
            Kernel::Before6_10 => libc::STATX_SUBVOL,
            Kernel::Before6_8 => libc::STATX_SUBVOL | libc::STATX_MNT_ID_UNIQUE,
        }
    }

    /// `stx`, the running kernel's answer to a mask without the band's
    /// [`unknown`](Kernel::unknown) bits, as the band answers it: the
    /// kernel gives `STATX_MNT_ID` unasked, and a filesystem may give its
    /// subvolume so.
    fn answer(self, mut stx: libc::statx) -> libc::statx {
        stx.stx_mask &= !self.unknown();
        if self.unknown() & libc::STATX_SUBVOL != 0 {
            stx.stx_subvol = 0;
        }
        if self == Kernel::Before6_8 {
            stx.stx_attributes_mask &= !u64::from(libc::STATX_ATTR_AUTOMOUNT.cast_unsigned());
        }
        stx
    }
}

#[cfg(test)]
thread_local! {
    /// The band this thread's `statx` answers as ([`answer_as`]).
    static KERNEL: std::cell::Cell<Kernel> = const { std::cell::Cell::new(Kernel::Running) };
}

/// Has every `statx` this thread makes through this module answer as
/// `kernel` does, until the guard it returns is dropped: the provider's
/// reads, its mount table's lookups, the walk's checks of what it opens
/// ([`super::ident`]) and a checked walk's reads through descriptors
/// ([`super::held`]). A walk's workers are other threads: a provider that
/// wraps the Linux provider sets the band on each as it starts
/// ([`Provider::worker_started`](crate::Provider::worker_started)).
#[cfg(test)]
pub(super) fn answer_as(kernel: Kernel) -> AnswerAs {
    AnswerAs(KERNEL.with(|band| band.replace(kernel)))
}

/// The band before an [`answer_as`], which dropping the guard restores.
#[cfg(test)]
#[must_use = "the band holds until the guard is dropped"]
pub(super) struct AnswerAs(Kernel);

#[cfg(test)]
impl Drop for AnswerAs {
    fn drop(&mut self) {
        KERNEL.with(|band| band.set(self.0));
    }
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

#[cfg(test)]
mod tests {
    use std::cell::OnceCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs::{self, File};
    use std::io;
    use std::os::fd::AsFd as _;
    use std::os::raw::c_int;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use duscope_testkit::TestEnv;

    use super::super::{LinuxProvider, Mounts, ident, mounts};
    use super::{BASIC, KERNEL, Kernel, answer_as, entry, statx, statx_at, statx_fd};
    use crate::{
        Attrs, Boundary, CheckedDir, DirHandle, DirId, Entry, Flags, Flush, HeldRoot, MountPoint,
        NameRef, Provider, ScanError, ScanEvent, Skip, VolumeClass, VolumeInfo, WalkOptions,
        WalkSummary, walk_with,
    };

    /// The bit of a `statx` attribute, as `stx_attributes` holds it.
    fn bit(attribute: c_int) -> u64 {
        u64::from(attribute.cast_unsigned())
    }

    #[test]
    fn p5_test_06_each_kernel_band_answers_without_what_it_lacks() {
        // A directory of the test's own, and /proc, a mount's root, which
        // every kernel from the floor marks so.
        let env = TestEnv::new();
        let own = File::open(env.tmp_dir()).unwrap();
        let read = |kernel| {
            let _band = answer_as(kernel);
            (
                statx_fd(own.as_fd(), BASIC).unwrap(),
                statx(None, c"/proc", BASIC).unwrap(),
            )
        };
        let (now, _) = read(Kernel::Running);
        // The id the mount table lists the directory's mount by, which a
        // kernel from the floor gives (`STATX_MNT_ID` alone).
        let listed = ident::table_mount_id(own.as_fd()).unwrap();
        let ids = libc::STATX_MNT_ID | libc::STATX_MNT_ID_UNIQUE;
        let (root, auto) = (
            bit(libc::STATX_ATTR_MOUNT_ROOT),
            bit(libc::STATX_ATTR_AUTOMOUNT),
        );
        let same = |stx: &libc::statx| {
            let (dev, ino) = ((stx.stx_dev_major, stx.stx_dev_minor), stx.stx_ino);
            (dev, ino, stx.stx_mode, stx.stx_mtime.tv_sec)
        };
        for kernel in Kernel::ALL {
            let (stx, proc_stx) = read(kernel);
            // What every kernel from the floor gives, as the running one
            // gives it.
            assert_eq!(same(&stx), same(&now), "{kernel:?}");
            let (mask, mnt_id) = (stx.stx_mask, stx.stx_mnt_id);
            match kernel {
                Kernel::Running => assert_eq!((mask, mnt_id), (now.stx_mask, now.stx_mnt_id)),
                // No subvolume id; the mount id as the running kernel
                // gives it.
                Kernel::Before6_10 => {
                    assert_eq!(mask & libc::STATX_SUBVOL, 0);
                    assert_eq!((mask & ids, mnt_id), (now.stx_mask & ids, now.stx_mnt_id));
                }
                // The id the table lists, never the unique one, and the
                // automount mark not vouched for.
                Kernel::Before6_8 => {
                    assert_eq!(mask & (libc::STATX_SUBVOL | libc::STATX_MNT_ID_UNIQUE), 0);
                    assert_eq!((mask & libc::STATX_MNT_ID != 0).then_some(mnt_id), listed);
                    assert_eq!(proc_stx.stx_attributes_mask & auto, 0);
                }
            }
            // /proc's entry: the root of a mount, marked and vouched for, on
            // a mount of its own.
            assert_ne!(proc_stx.stx_attributes & root, 0, "{kernel:?}");
            assert_ne!(proc_stx.stx_attributes_mask & root, 0, "{kernel:?}");
            let proc_entry = entry(NameRef::from("proc"), &proc_stx, Attrs::Basic);
            assert_eq!(proc_entry.boundary, Boundary::Mount, "{kernel:?}");
            assert!(proc_entry.flags.contains(Flags::MOUNT_ROOT), "{kernel:?}");
            assert_ne!(proc_entry.mnt_id, 0, "{kernel:?}");
            assert_ne!(proc_entry.mnt_id, mnt_id, "{kernel:?}");
        }
    }

    #[test]
    fn p5_test_06_before_linux_6_10_a_subvolume_is_another_device_in_the_same_mount() {
        // Without `STATX_SUBVOL`, a directory on another device than the
        // directory listing it is another subvolume (btrfs's) where both are
        // on one mount, and a mount where they are not.
        let env = TestEnv::new();
        let root = fs::canonicalize(env.tmp_dir()).unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        let _band = answer_as(Kernel::Before6_10);
        let provider = LinuxProvider::new();
        let top = provider.root(&root, &WalkOptions::default()).unwrap();
        let dir = DirHandle::new(DirId::ROOT, Some(root.clone()), &top, None, None);
        let fd = File::open(&root).unwrap();
        let stx = statx_at(fd.as_fd(), &NameRef::from("sub"), BASIC).unwrap();
        assert_eq!(stx.stx_mask & libc::STATX_SUBVOL, 0);
        let mut sub = entry(NameRef::from("sub"), &stx, Attrs::Basic);
        provider.mounts.fill_mnt_id(&mut sub, &dir, fd.as_fd());
        assert_ne!(sub.mnt_id, 0);
        assert_eq!((sub.mnt_id, sub.dev), (dir.mnt_id(), dir.dev()));
        let subvolume = |e: &Entry| provider.subvolume(fd.as_fd(), &dir, e, &stx, &OnceCell::new());
        assert!(!subvolume(&sub));
        let other_device = Entry {
            dev: sub.dev ^ 1,
            ..sub.clone()
        };
        assert!(subvolume(&other_device));
        let other_mount = Entry {
            mnt_id: sub.mnt_id + 1,
            ..other_device
        };
        assert!(!subvolume(&other_mount));
    }

    #[test]
    fn p5_test_06_each_kernel_band_meets_a_mount_below_a_folder_and_the_mount_around_a_folder() {
        // As each band answers: /proc, listed in /, is the root of a mount
        // of its own, which the walk does not cross unasked; and a folder in
        // /proc, which nothing is mounted on, is on /proc's mount, a kernel
        // filesystem, however the provider reads its mount: at its path (a
        // link followed into the middle of a mount), at its name in its
        // folder, through a descriptor of it, or entered.
        let slash = Path::new("/");
        let inside = Path::new("/proc/self/fdinfo");
        let table = Mounts::default().mnt_id_of(Path::new("/proc"));
        assert_ne!(table, 0);
        for kernel in Kernel::ALL {
            let _band = answer_as(kernel);
            let provider = LinuxProvider::new();
            let opts = WalkOptions::default();
            let top = provider.root(slash, &opts).unwrap();
            let dir = DirHandle::new(DirId::ROOT, Some(slash.to_path_buf()), &top, None, None);
            let (mut listed, mut errs) = (Vec::new(), Vec::new());
            provider
                .read_dir(&dir, &opts, &mut listed, &mut errs)
                .unwrap();
            let proc = listed
                .iter()
                .find(|e| e.name.as_bytes() == b"proc")
                .unwrap_or_else(|| panic!("{kernel:?}: no /proc in {errs:?}"));
            assert_eq!(proc.boundary, Boundary::Mount, "{kernel:?}");
            assert!(proc.flags.contains(Flags::MOUNT_ROOT), "{kernel:?}");
            assert!(!provider.untriggered_automount(proc), "{kernel:?}");
            assert_ne!(proc.mnt_id, 0, "{kernel:?}");
            assert_ne!(proc.mnt_id, dir.mnt_id(), "{kernel:?}");
            if kernel == Kernel::Before6_8 {
                assert_eq!(proc.mnt_id, table);
            }
            let parent = File::open(inside.parent().unwrap()).unwrap();
            let held = File::open(inside).unwrap();
            let read = [
                ("at its path", provider.mount_info(inside, 0)),
                (
                    "at its name",
                    mounts::mount_info_at(parent.as_fd(), &NameRef::from("fdinfo")),
                ),
                ("through a descriptor", mounts::volume_of_fd(held.as_fd())),
                ("entered", provider.volume(inside)),
            ];
            for (how, volume) in read {
                let volume = volume.unwrap();
                assert_eq!(
                    (
                        volume.mount_point.as_path(),
                        volume.fs_type.as_str(),
                        volume.class
                    ),
                    (Path::new("/proc"), "proc", VolumeClass::Kernel),
                    "{kernel:?}, {how}"
                );
                assert_eq!(volume.mnt_id, table, "{kernel:?}, {how}");
            }
        }
    }

    /// The Linux provider, every `statx` of it answering as `kernel` does
    /// on the walk's workers; the test sets the band on its own thread,
    /// which reads the root.
    struct AsKernel {
        inner: LinuxProvider,
        kernel: Kernel,
    }

    impl Provider for AsKernel {
        fn read_dir(
            &self,
            dir: &DirHandle,
            opts: &WalkOptions,
            out: &mut Vec<Entry>,
            errs: &mut Vec<ScanError>,
        ) -> io::Result<()> {
            self.inner.read_dir(dir, opts, out, errs)
        }

        fn read_dir_split(
            &self,
            dir: &DirHandle,
            opts: &WalkOptions,
            out: &mut Vec<Entry>,
            errs: &mut Vec<ScanError>,
            later: &mut Vec<NameRef>,
        ) -> io::Result<()> {
            self.inner.read_dir_split(dir, opts, out, errs, later)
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
            self.inner
                .read_dir_streaming(dir, opts, out, errs, later, flush)
        }

        fn stat_names(
            &self,
            dir: &DirHandle,
            names: &[NameRef],
            opts: &WalkOptions,
            out: &mut Vec<Entry>,
            errs: &mut Vec<ScanError>,
        ) -> io::Result<()> {
            self.inner.stat_names(dir, names, opts, out, errs)
        }

        fn times_listing(&self) -> bool {
            self.inner.times_listing()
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

        /// A worker lives as long as the walk: the band holds on it to the
        /// end.
        fn worker_started(&self) {
            KERNEL.with(|band| band.set(self.kernel));
            self.inner.worker_started();
        }
    }

    /// What a walk read: each entry by its path, each volume row's type and
    /// reason by its mount point, the directories it listed and did not
    /// enter, and its summary.
    struct Seen {
        entries: BTreeMap<PathBuf, Entry>,
        volumes: BTreeMap<PathBuf, (String, Option<Skip>)>,
        skipped: BTreeMap<PathBuf, Skip>,
        summary: WalkSummary,
    }

    fn walk(provider: &dyn Provider, root: &Path, opts: &WalkOptions) -> Seen {
        let mut dirs: BTreeMap<DirId, PathBuf> = BTreeMap::new();
        let (mut entries, mut volumes, mut skipped) =
            (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        let summary = walk_with(provider, root, opts, |event| match event {
            ScanEvent::Entry(entry) => {
                let path = if entry.dir == Some(DirId::ROOT) {
                    root.to_owned()
                } else {
                    dirs[&entry.parent].join(entry.name.as_os_str())
                };
                if let Some(id) = entry.dir {
                    dirs.insert(id, path.clone());
                }
                entries.insert(path, entry);
            }
            ScanEvent::Volume(volume) => {
                volumes.insert(volume.mount_point, (volume.fs_type, volume.reason));
            }
            ScanEvent::Skipped { dir, reason, .. } => {
                skipped.insert(dirs[&dir].clone(), reason);
            }
            _ => {}
        })
        .unwrap();
        Seen {
            entries,
            volumes,
            skipped,
            summary,
        }
    }

    /// The hold a scan from a shell takes on `root`.
    fn hold(root: &Path) -> Arc<HeldRoot> {
        let parent = CheckedDir::open(root.parent().unwrap()).unwrap();
        Arc::new(parent.hold(root.file_name().unwrap()).unwrap())
    }

    /// An entry as every kernel from the floor reads it: without its mount
    /// id, whose kind is the band's (the unique one from 6.8), and the ids
    /// the walk numbers its directories by.
    fn alike(entry: &Entry) -> Entry {
        Entry {
            parent: DirId::ROOT,
            dir: entry.dir.map(|_| DirId::ROOT),
            mnt_id: 0,
            ..entry.clone()
        }
    }

    #[test]
    fn p5_test_06_a_walk_reads_a_tree_alike_as_each_kernel_band() {
        // Each kind of entry, and a directory wider than one batch of
        // `statx` calls, part of which other workers read. Walked by the
        // Linux provider answering as each band does, from a shell's held
        // root and without one, following links and not: the same entries,
        // each on the one mount, the one volume row; before 6.8 by the id the
        // mount table lists.
        let env = TestEnv::new();
        let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        fs::write(root.join("a/b/c/file"), b"file").unwrap();
        fs::write(root.join("a/linked"), b"linked").unwrap();
        fs::hard_link(root.join("a/linked"), root.join("a/b/linked")).unwrap();
        symlink("a/b", root.join("to-b")).unwrap();
        symlink("nowhere", root.join("dangling")).unwrap();
        fs::create_dir(root.join("wide")).unwrap();
        for i in 0..2_500 {
            fs::write(root.join(format!("wide/{i}")), b"").unwrap();
        }
        let table = Mounts::default().mnt_id_of(&root);
        assert_ne!(table, 0);
        for held in [false, true] {
            for follow_symlinks in [false, true] {
                let seen: Vec<(Kernel, Seen)> = Kernel::ALL
                    .into_iter()
                    .map(|kernel| {
                        let _band = answer_as(kernel);
                        let provider = AsKernel {
                            inner: LinuxProvider::new(),
                            kernel,
                        };
                        let opts = WalkOptions {
                            follow_symlinks,
                            threads: 4,
                            held_root: held.then(|| hold(&root)),
                            ..WalkOptions::default()
                        };
                        (kernel, walk(&provider, &root, &opts))
                    })
                    .collect();
                let running = &seen[0].1;
                assert!(running.entries.contains_key(&root.join("wide/2499")));
                for (kernel, seen) in &seen {
                    let case = format!("{kernel:?}, held {held}, following {follow_symlinks}");
                    let read = |seen: &Seen| -> BTreeMap<PathBuf, Entry> {
                        seen.entries
                            .iter()
                            .map(|(p, e)| (p.clone(), alike(e)))
                            .collect()
                    };
                    assert_eq!(read(seen), read(running), "{case}");
                    assert_eq!(seen.volumes, running.volumes, "{case}");
                    assert_eq!(seen.volumes.len(), 1, "{case}");
                    assert_eq!(seen.skipped, running.skipped, "{case}");
                    assert_eq!(seen.summary.vanished, 0, "{case}");
                    let ids: BTreeSet<u64> = seen.entries.values().map(|e| e.mnt_id).collect();
                    assert_eq!(ids.len(), 1, "{case}: {ids:?}");
                    assert!(!ids.contains(&0), "{case}");
                    if *kernel == Kernel::Before6_8 {
                        assert_eq!(ids, BTreeSet::from([table]), "{case}");
                    }
                }
            }
        }
    }
}
