//! What the check of a directory a walk opens reads of the descriptor on
//! Linux, beyond `fstat` ([`crate::platform::posix`]'s `identity`), and only
//! where `fstat` differs from the listing: whether it is a mount's root and
//! which mount it is on, and whether its filesystem's inode numbers are not
//! stable.

use std::io;
use std::os::fd::{AsFd as _, BorrowedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use super::{fs_magic, mounts, statx};

/// Whether the directory open on `fd` is the root of a mount, where the
/// kernel vouches for `STATX_ATTR_MOUNT_ROOT` in `stx_attributes_mask` (from
/// Linux 5.8; `None` before), and the id of the mount it is on, asked as a
/// listing asks it (`STATX_MNT_ID_UNIQUE` with `STATX_MNT_ID`): the id no
/// other mount is given, from Linux 6.8; the one a later mount can be
/// given, from 5.8; none before.
pub(in crate::platform) fn mount_of(fd: BorrowedFd<'_>) -> io::Result<(Option<bool>, Option<u64>)> {
    let stx = statx::statx_fd(fd, libc::STATX_MNT_ID | libc::STATX_MNT_ID_UNIQUE)?;
    let bit = u64::from(libc::STATX_ATTR_MOUNT_ROOT.cast_unsigned());
    let root = (stx.stx_attributes_mask & bit != 0).then_some(stx.stx_attributes & bit != 0);
    let id = (stx.stx_mask & (libc::STATX_MNT_ID | libc::STATX_MNT_ID_UNIQUE) != 0)
        .then_some(stx.stx_mnt_id);
    Ok((root, id))
}

/// The id of the mount the directory open on `fd` is on as the mount table
/// lists it (`STATX_MNT_ID` alone: the id a later mount can be given), from
/// Linux 5.8; `None` before. A listing that read its mount ids from the
/// table (the fallback provider's) has this kind where [`mount_of`] gives
/// the other from 6.8, which the kernel numbers above every id of this
/// kind, so neither is taken for the other.
pub(in crate::platform) fn table_mount_id(fd: BorrowedFd<'_>) -> io::Result<Option<u64>> {
    let stx = statx::statx_fd(fd, libc::STATX_MNT_ID)?;
    Ok((stx.stx_mask & libc::STATX_MNT_ID != 0).then_some(stx.stx_mnt_id))
}

/// The filesystems whose inode numbers are not stable, by the magic number
/// `fstatfs` gives (`linux/magic.h`), each with what numbers its inodes.
mod magic {
    /// vfat and msdos: `fat_build_inode` numbers an inode `iunique` each
    /// time it is read in, so a directory evicted comes back with another.
    pub(super) const MSDOS: u32 = 0x4D44;
    /// exFAT: `exfat_build_inode`, as FAT.
    pub(super) const EXFAT: u32 = 0x2011_BAB0;
    /// fuse and fuseblk: the server's numbers (libfuse's high-level API
    /// numbers nodes as it looks them up, unless mounted with `use_ino`),
    /// and a mount's root reads `FUSE_ROOT_ID` until the server is asked.
    pub(super) const FUSE: u32 = 0x6573_5546;
    /// vboxsf: `vboxsf_new_inode` numbers an inode when it is made, not from
    /// the host's file.
    pub(super) const VBOXSF: u32 = 0x786F_4256;
    /// proc, read only as a walk's root: `proc_pid_make_inode` numbers a
    /// process's directories `get_next_ino` each time it makes them.
    pub(super) const PROC: u32 = 0x9FA0;
    /// overlay: a directory's number is the overlay's own unless `xino` is
    /// on (`Documentation/filesystems/overlayfs.rst`, "Persistent `st_ino`").
    pub(super) const OVERLAY: u32 = 0x794C_7630;
    /// cifs and smb3: without the server's numbers (mounted `noserverino`,
    /// or the client gave them up on a server whose numbers clash) the
    /// client numbers inodes `iunique` itself, each time it makes one
    /// (`cifs_fill_uniqueid`).
    pub(super) const CIFS: u32 = 0xFF53_4D42;
    pub(super) const SMB2: u32 = 0xFE53_4D42;
}

/// Whether the filesystem holding the directory open on `fd` is one whose
/// inode numbers are not stable ([`magic`]): an overlay and a CIFS mount by
/// the mount table's options for the descriptor's mount
/// ([`unstable_by_options`]).
pub(in crate::platform) fn unstable(fd: BorrowedFd<'_>) -> bool {
    match fs_magic(fd) {
        Ok(magic::MSDOS | magic::EXFAT | magic::FUSE | magic::VBOXSF | magic::PROC) => true,
        Ok(magic @ (magic::OVERLAY | magic::CIFS | magic::SMB2)) => unstable_mount(fd, magic),
        _ => false,
    }
}

/// Whether a mount of the filesystem `magic` whose mount table options are
/// `options` numbers its inodes again: every overlay but one with `xino=on`,
/// and a CIFS mount without `serverino`, which the kernel prints only while
/// the client uses the server's numbers (`cifs_show_options` never prints
/// `noserverino`). A mount whose options cannot be read (`options` empty)
/// is taken as one that numbers again.
fn unstable_by_options(magic: u32, options: &[String]) -> bool {
    let has = |wanted: &str| options.iter().any(|o| o == wanted);
    match magic {
        magic::OVERLAY => !has("xino=on"),
        magic::CIFS | magic::SMB2 => !has("serverino"),
        _ => false,
    }
}

/// What [`unstable_by_options`] answered, by the filesystem's magic number,
/// the mount and the device: read once per mount, since an overlay without
/// `xino` can number every directory again. The mount is its id as
/// [`mount_of`] gives it: from Linux 6.8 the id is never given to another
/// mount; from 5.8 to 6.7 a mount made after another was unmounted can take
/// its id and its device, and the answer of the first. Before 5.8, which
/// gives no id, it is the scan ([`new_scan`]): a mount of the same type made
/// during a scan on the device of one unmounted takes the first's answer for
/// the rest of the scan, which costs the weaker rule on an overlay with
/// `xino=on` or a CIFS mount with `serverino`, or on one without, the full
/// check, which reports a directory numbered again there vanished.
static OPTIONS: Mutex<Vec<(OptionsOf, bool)>> = Mutex::new(Vec::new());

/// The mount an answer of [`OPTIONS`] is for: its filesystem's magic
/// number, its id or, where the kernel gives none, the scan, and its
/// device.
type OptionsOf = (u32, MountKey, u64);

/// A mount by its id, or before Linux 5.8 by the scan ([`SCAN`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MountKey {
    Id(u64),
    Scan(u64),
}

/// The scan the answers [`OPTIONS`] keeps without a mount id are for.
static SCAN: AtomicU64 = AtomicU64::new(0);

/// The most answers [`OPTIONS`] keeps; past it, it starts again.
const OPTIONS_KEPT: usize = 256;

/// Starts a scan: the answers [`OPTIONS`] keeps without a mount id are not
/// taken again. Each provider made starts one.
pub(in crate::platform) fn new_scan() {
    SCAN.fetch_add(1, Ordering::Relaxed);
}

/// [`unstable_by_options`] of the mount holding the directory open on `fd`,
/// whose filesystem is `magic`, kept in [`OPTIONS`].
fn unstable_mount(fd: BorrowedFd<'_>, magic: u32) -> bool {
    let read = || unstable_by_options(magic, &mounts::options_of_fd(fd).unwrap_or_default());
    let Some(key) = options_key(fd, magic) else {
        return read();
    };
    let mut kept = OPTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&(_, found)) = kept.iter().find(|(k, _)| *k == key) {
        return found;
    }
    let found = read();
    if kept.len() >= OPTIONS_KEPT {
        kept.clear();
    }
    kept.push((key, found));
    found
}

/// What [`OPTIONS`] keeps the answer for the directory open on `fd`, on a
/// filesystem of `magic`, under: its mount by the id [`mount_of`] gives, or
/// by the scan where the kernel gives none, and its device. `None` where
/// its device cannot be read.
fn options_key(fd: BorrowedFd<'_>, magic: u32) -> Option<OptionsOf> {
    let mount = match mount_of(fd) {
        Ok((_, Some(id))) => MountKey::Id(id),
        _ => MountKey::Scan(SCAN.load(Ordering::Relaxed)),
    };
    let (dev, _) = crate::platform::posix::unlink::fd_ident(fd).ok()?;
    Some((magic, mount, dev))
}

/// `fstatfs`'s magic numbers of the filesystems that mount another on a
/// directory when it is opened, with no mark `statx` reports on its entry
/// (`STATX_ATTR_AUTOMOUNT` is an inode's `S_AUTOMOUNT`; these mark the
/// dentry).
mod automounter {
    /// autofs: the root of a direct map's mount, and an indirect map's keys
    /// in the root of its mount (`autofs_d_automount`).
    pub(super) const AUTOFS: u32 = 0x0187;
    /// ZFS: each snapshot listed in `.zfs/snapshot` (`zpl_snapdir_lookup`).
    pub(super) const ZFS: u32 = 0x2FC1_2FC1;
}

/// The inode number of ZFS's `.zfs/snapshot` (`ZFSCTL_INO_SNAPDIR`).
const ZFS_SNAPDIR_INO: u64 = 0xFFFF_FFFF_FFFD;

/// Whether `mount`, a mount the walk crossed into, is an automounter's:
/// the root of an autofs mount, which is a direct map's point. A network
/// mount for the walk: entered only under `--include-network`.
pub(crate) fn automounter(mount: &crate::VolumeInfo) -> bool {
    mount.fs_type == "autofs"
}

/// Where the directories `dir` lists have a filesystem mounted on them when
/// the walk opens them, and the class the walk enters it as: the root of an
/// autofs mount, an indirect map's, whose keys mount a share (network); and
/// ZFS's `.zfs/snapshot`, whose names mount the snapshots (local). `None`
/// elsewhere. A directory on a mount the walk met as autofs's is the first
/// (as before Linux 5.8, whose listing marks no mount's root); otherwise
/// asked only of a mount's root and of a directory numbered as
/// `.zfs/snapshot` is, through the descriptor the walk keeps for `dir`.
pub(crate) fn automounts_below(dir: &crate::DirHandle) -> Option<crate::VolumeClass> {
    if dir.on_automounter {
        return Some(crate::VolumeClass::Network);
    }
    let snapshots = dir.ino == ZFS_SNAPDIR_INO;
    if !dir.mount_root && !snapshots {
        return None;
    }
    let magic = match dir.kept_fd() {
        Some(fd) => fs_magic(fd.as_fd()),
        None => crate::platform::posix::reopen(dir).and_then(|fd| fs_magic(fd.as_fd())),
    };
    match magic.ok()? {
        automounter::AUTOFS if dir.mount_root => Some(crate::VolumeClass::Network),
        automounter::ZFS if snapshots => Some(crate::VolumeClass::Local),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::fd::AsFd as _;

    use duscope_testkit::TestEnv;

    use super::super::mounts;
    use super::super::statx::{Kernel, answer_as};
    use super::{
        MountKey, magic, mount_of, new_scan, options_key, table_mount_id, unstable_by_options,
        unstable_mount,
    };

    #[test]
    fn p5_test_06_each_kernel_band_gives_the_mount_ids_it_has() {
        // A directory of the test's own, and /proc, a mount's root.
        let env = TestEnv::new();
        let (own, proc) = (
            File::open(env.tmp_dir()).unwrap(),
            File::open("/proc").unwrap(),
        );
        for (what, file) in [("own", &own), ("/proc", &proc)] {
            let fd = file.as_fd();
            // As the running kernel answers: the mark of a mount's root and
            // the id the table lists from 5.8, which is the one a listing
            // reads to 6.7 and the unique one from 6.8.
            let (root, id) = mount_of(fd).unwrap();
            let listed = table_mount_id(fd).unwrap();
            for kernel in Kernel::ALL {
                let _band = answer_as(kernel);
                let want = match kernel {
                    Kernel::Running | Kernel::Before6_10 => ((root, id), listed),
                    Kernel::Before6_8 => ((root, listed), listed),
                    Kernel::Before5_8 => ((None, None), None),
                };
                let got = (mount_of(fd).unwrap(), table_mount_id(fd).unwrap());
                assert_eq!(got, want, "{what}, {kernel:?}");
            }
            // Where the kernel marks roots, /proc is one and the test's
            // directory is not.
            if let Some(root) = root {
                assert_eq!(root, what == "/proc", "{what}");
            }
        }
    }

    #[test]
    fn p5_test_06_before_linux_5_8_a_mounts_options_are_kept_for_the_scan() {
        // An overlay's or a CIFS mount's directory, read as Linux 5.4 to 5.7
        // answers: its mount has no id, so the answer of its options is kept
        // for the scan and read again by the next, and the options are found
        // by the descriptor's path in the mount table.
        let env = TestEnv::new();
        let dir = File::open(env.tmp_dir()).unwrap();
        let fd = dir.as_fd();
        let options = mounts::options_of_fd(fd).unwrap();
        let (_, id) = mount_of(fd).unwrap();
        let listed = table_mount_id(fd).unwrap();
        {
            let _band = answer_as(Kernel::Before5_8);
            assert_eq!(mounts::options_of_fd(fd).unwrap(), options);
            let first = options_key(fd, magic::OVERLAY).unwrap();
            assert!(matches!(first.1, MountKey::Scan(_)), "{first:?}");
            new_scan();
            let next = options_key(fd, magic::OVERLAY).unwrap();
            assert!(matches!(next.1, MountKey::Scan(_)), "{next:?}");
            assert_ne!(next, first);
            for magic in [magic::OVERLAY, magic::CIFS] {
                assert_eq!(
                    unstable_mount(fd, magic),
                    unstable_by_options(magic, &options),
                    "{magic:#x}"
                );
            }
        }
        // From 5.8 by the mount's id: to 6.7 the one the table lists, from
        // 6.8 the one no other mount is given; by the scan on a kernel that
        // gives none.
        for (kernel, id) in [(Kernel::Before6_8, listed), (Kernel::Running, id)] {
            let _band = answer_as(kernel);
            let (_, mount, _) = options_key(fd, magic::OVERLAY).unwrap();
            match id {
                Some(id) => assert_eq!(mount, MountKey::Id(id), "{kernel:?}"),
                None => assert!(matches!(mount, MountKey::Scan(_)), "{kernel:?}"),
            }
        }
    }

    #[test]
    fn p5_sec_12_a_cifs_mount_is_unstable_without_the_servers_numbers() {
        let options = |line: &str| -> Vec<String> { line.split(',').map(str::to_owned).collect() };
        for cifs in [magic::CIFS, magic::SMB2] {
            // The server's numbers in use: `cifs_show_options` prints
            // `serverino`.
            let server = options("rw,relatime,vers=3.1.1,cache=strict,uid=0,serverino,actimeo=1");
            assert!(!unstable_by_options(cifs, &server));
            // Mounted `noserverino`: the kernel prints neither word.
            let client = options("rw,relatime,vers=3.1.1,cache=strict,uid=0,actimeo=1");
            assert!(unstable_by_options(cifs, &client));
            // The client gave the server's numbers up (a clash it met
            // during the mount's life): neither word either.
            let given_up = options("rw,relatime,vers=1.0,cache=strict,uid=0,mapposix");
            assert!(unstable_by_options(cifs, &given_up));
            // The word the kernel never prints, and a table that could not
            // be read.
            assert!(unstable_by_options(cifs, &options("rw,noserverino")));
            assert!(unstable_by_options(cifs, &[]));
        }
        // An overlay, by `xino=on` alone.
        let overlay = |line| unstable_by_options(magic::OVERLAY, &options(line));
        assert!(!overlay("rw,lowerdir=/l,upperdir=/u,workdir=/w,xino=on"));
        assert!(overlay("rw,lowerdir=/l,upperdir=/u,workdir=/w,xino=off"));
        assert!(overlay("rw,lowerdir=/l,upperdir=/u,workdir=/w"));
    }
}
