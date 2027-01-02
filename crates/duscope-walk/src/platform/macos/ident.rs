//! What the check of a directory a walk opens reads of the descriptor on
//! macOS, beyond `fstat` ([`crate::platform::posix`]'s `identity`).
//!
//! Its identity as its listing read the directory's entry:
//! `fgetattrlist(2)` of the descriptor under `FSOPT_RETURN_REALDEV`, the
//! device of the volume itself and the file id. `fstat` gives the device
//! the volumes of a volume group share, and for the group's second root
//! (the Data volume's, `/System/Volumes/Data`) an inode of the kernel's
//! making in place of its 2. Where a filesystem cannot answer, the listing
//! took `lstat`'s numbers, which `fstat` gives.
//!
//! Whether it is the root of the volume it is on. And whether the volume's
//! file ids are not stable.
//!
//! How many hard links a folder that is about to be emptied has
//! ([`folder_links`]), which `fstat` does not say: its count for a folder
//! is of the subdirectories.
//!
//! Beside these, where an automounter mounts a volume on a directory the
//! walk opens: autofs, which macOS mounts its maps with.

use std::io;
use std::os::fd::BorrowedFd;

use super::bulk;
use super::ffi::{self, AttrBuf};

/// The record: its length, the returned attributes (five groups), the
/// device and the file id.
const RECORD_BYTES: usize = 4 + 20 + 4 + 8;

/// The attributes asked for, in packing order.
const COMMON: libc::attrgroup_t =
    libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_DEVID | libc::ATTR_CMN_FILEID;

/// `FSOPT_RETURN_REALDEV`: the device of the volume itself, as a listing
/// reads it.
const OPTIONS: u32 = libc::FSOPT_PACK_INVAL_ATTRS | libc::FSOPT_RETURN_REALDEV;

fn request() -> libc::attrlist {
    libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: COMMON,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    }
}

/// The device and inode of the file open on `fd`, as a listing reads them;
/// `None` where the filesystem does not answer, and a listing read
/// `lstat`'s numbers, which are `fstat`'s.
pub(in crate::platform) fn of_fd(fd: BorrowedFd<'_>) -> io::Result<Option<(u64, u64)>> {
    let mut buf = AttrBuf::new(RECORD_BYTES);
    match ffi::fgetattrlist_with(fd, &request(), &mut buf, OPTIONS) {
        Ok(()) => Ok(decode(buf.bytes())),
        Err(e) if bulk::unsupported(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The record of [`volume_root`]: its length, the returned attributes and
/// the mount status.
const MOUNT_STATUS_BYTES: usize = 4 + 20 + 4;

/// Whether the directory open on `fd` is the root of the volume it is on:
/// `ATTR_DIR_MOUNTSTATUS`'s `DIR_MNTSTATUS_MNTPOINT`, which the kernel gives
/// a volume's root (`VROOT`). `None` where the filesystem does not return
/// it.
pub(in crate::platform) fn volume_root(fd: BorrowedFd<'_>) -> io::Result<Option<bool>> {
    let request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: libc::ATTR_DIR_MOUNTSTATUS,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = AttrBuf::new(MOUNT_STATUS_BYTES);
    match ffi::fgetattrlist_with(fd, &request, &mut buf, libc::FSOPT_PACK_INVAL_ATTRS) {
        Ok(()) => Ok(decode_mount_status(buf.bytes())),
        Err(e) if bulk::unsupported(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether a [`volume_root`] record marks a volume's root, when the
/// filesystem returned the mount status.
fn decode_mount_status(bytes: &[u8]) -> Option<bool> {
    let word = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
    };
    // The returned set: common, volume, then directory attributes.
    if word(12)? & libc::ATTR_DIR_MOUNTSTATUS == 0 {
        return None;
    }
    Some(word(24)? & libc::DIR_MNTSTATUS_MNTPOINT != 0)
}

/// The record of [`folder_links`]: its length, the returned attributes and
/// the link count.
const FOLDER_LINKS_BYTES: usize = 4 + 20 + 4;

/// How many hard links the folder open on `fd` has, as a listing reads
/// them (`ATTR_DIR_LINKCOUNT`): 1 on APFS, and more on HFS+ for a folder
/// linked as Time Machine links one. `None` where the filesystem does not
/// return it.
pub(in crate::platform) fn folder_links(fd: BorrowedFd<'_>) -> io::Result<Option<u32>> {
    let request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: libc::ATTR_DIR_LINKCOUNT,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = AttrBuf::new(FOLDER_LINKS_BYTES);
    match ffi::fgetattrlist_with(fd, &request, &mut buf, libc::FSOPT_PACK_INVAL_ATTRS) {
        Ok(()) => Ok(decode_folder_links(buf.bytes())),
        Err(e) if bulk::unsupported(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The link count of a [`folder_links`] record, when the filesystem
/// returned it.
fn decode_folder_links(bytes: &[u8]) -> Option<u32> {
    let word = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
    };
    // The returned set: common, volume, then directory attributes.
    if word(12)? & libc::ATTR_DIR_LINKCOUNT == 0 {
        return None;
    }
    word(24)
}

/// Whether `mount`, a mount the walk crossed into, is an automounter's: an
/// autofs mount, a direct map's point or a map's root (`/net`, `auto_home`'s
/// `/System/Volumes/Data/home`). A network mount for the walk: entered only
/// under `--include-network`.
pub(crate) fn automounter(mount: &crate::VolumeInfo) -> bool {
    mount.fs_type == "autofs"
}

/// Where the directories `dir` lists have a filesystem mounted on them when
/// the walk opens them, and the class the walk enters it as: each name in a
/// directory of an autofs mount (a map's keys: `auto_home`'s users,
/// `-hosts`'s servers), which mounts what the map gives it (network).
/// `None` elsewhere. Read from the walk's record of the mount `dir` is on:
/// nothing is asked of the system.
pub(crate) fn automounts_below(dir: &crate::DirHandle) -> Option<crate::VolumeClass> {
    dir.on_automounter.then_some(crate::VolumeClass::Network)
}

/// The volume types whose file ids are not stable, by `f_fstypename`,
/// until each is measured: FAT and exFAT, whose files have no number of
/// their own on disk.
const UNSTABLE: [&[u8]; 2] = [b"msdos", b"exfat"];

/// macFUSE's types, whose numbers are the server's, by the start of
/// `f_fstypename`: a volume mounted with `fstypename=` can report a longer
/// name than these (to be measured with macFUSE).
const UNSTABLE_FUSE: [&[u8]; 2] = [b"macfuse", b"osxfuse"];

/// Whether the volume holding the file open on `fd` is of a type whose
/// file ids are not stable ([`unstable_type`]).
pub(in crate::platform) fn unstable(fd: BorrowedFd<'_>) -> bool {
    ffi::fstatfs(fd).is_ok_and(|stat| {
        let name = stat.f_fstypename.map(libc::c_char::cast_unsigned);
        let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        unstable_type(&name[..len])
    })
}

/// Whether a volume of type `name` (`f_fstypename`) has file ids that are
/// not stable: one of [`UNSTABLE`], or a name [`UNSTABLE_FUSE`] starts.
fn unstable_type(name: &[u8]) -> bool {
    UNSTABLE.contains(&name) || UNSTABLE_FUSE.iter().any(|fuse| name.starts_with(fuse))
}

/// The device and inode of `path`, a final link not followed, as a listing
/// reads them: the identity a test's handle of a directory it did not list
/// takes.
#[cfg(test)]
pub(in crate::platform) fn of_path(path: &std::path::Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let mut buf = AttrBuf::new(RECORD_BYTES);
    let c_path = crate::platform::posix::c_path(path)?;
    match ffi::getattrlist(
        &c_path,
        &request(),
        &mut buf,
        OPTIONS | libc::FSOPT_NOFOLLOW,
    ) {
        Ok(()) => {
            if let Some(ident) = decode(buf.bytes()) {
                return Ok(ident);
            }
        }
        Err(e) if !bulk::unsupported(&e) => return Err(e),
        Err(_) => {}
    }
    std::fs::symlink_metadata(path).map(|meta| (meta.dev(), meta.ino()))
}

/// The device and file id of a record, when the filesystem returned both.
fn decode(bytes: &[u8]) -> Option<(u64, u64)> {
    let word = |at: usize| bytes.get(at..at + 4).map(|b| [b[0], b[1], b[2], b[3]]);
    let returned = u32::from_ne_bytes(word(4)?);
    let both = libc::ATTR_CMN_DEVID | libc::ATTR_CMN_FILEID;
    if returned & both != both {
        return None;
    }
    let dev = i32::from_ne_bytes(word(24)?);
    let ino = u64::from_ne_bytes(bytes.get(28..36)?.try_into().ok()?);
    Some((bulk::dev(dev), ino))
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd as _;

    use super::{
        decode, decode_folder_links, decode_mount_status, folder_links, unstable_type, volume_root,
    };

    #[test]
    fn p5_sec_12_a_record_gives_the_device_and_file_id_only_when_both_were_returned() {
        let record = |returned: u32| {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&36_u32.to_ne_bytes());
            bytes.extend_from_slice(&returned.to_ne_bytes());
            bytes.extend_from_slice(&[0; 16]);
            bytes.extend_from_slice(&16_777_234_i32.to_ne_bytes());
            bytes.extend_from_slice(&2_u64.to_ne_bytes());
            bytes
        };
        let both = libc::ATTR_CMN_DEVID | libc::ATTR_CMN_FILEID;
        assert_eq!(decode(&record(both)), Some((16_777_234, 2)));
        assert_eq!(decode(&record(libc::ATTR_CMN_DEVID)), None);
        assert_eq!(decode(&record(both)[..30]), None);
    }

    #[test]
    fn p5_sec_12_macfuse_types_are_unstable_by_the_start_of_their_name() {
        for name in [
            "msdos",
            "exfat",
            "macfuse",
            "osxfuse",
            "macfuse_sshfs",
            "osxfuse_x",
        ] {
            assert!(unstable_type(name.as_bytes()), "{name}");
        }
        for name in ["apfs", "hfs", "smbfs", "msdosx", "exfat2", "macfus", "fuse"] {
            assert!(!unstable_type(name.as_bytes()), "{name}");
        }
    }

    #[test]
    fn p5_sec_12_a_volumes_root_is_told_from_its_descriptor() {
        let open = |path: &str| std::fs::File::open(path).unwrap();
        // The boot volume's root, and a directory on the Data volume.
        assert_eq!(volume_root(open("/").as_fd()).unwrap(), Some(true));
        let tmp = std::env::temp_dir();
        let dir = std::fs::File::open(&tmp).unwrap();
        assert_eq!(volume_root(dir.as_fd()).unwrap(), Some(false));
        // A record without the mount status says nothing.
        let record = |returned: u32, status: u32| {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&28_u32.to_ne_bytes());
            bytes.extend_from_slice(&[0; 8]);
            bytes.extend_from_slice(&returned.to_ne_bytes());
            bytes.extend_from_slice(&[0; 8]);
            bytes.extend_from_slice(&status.to_ne_bytes());
            bytes
        };
        let returned = libc::ATTR_DIR_MOUNTSTATUS;
        let root = libc::DIR_MNTSTATUS_MNTPOINT;
        assert_eq!(decode_mount_status(&record(returned, root)), Some(true));
        assert_eq!(decode_mount_status(&record(returned, 0)), Some(false));
        assert_eq!(decode_mount_status(&record(0, root)), None);
        assert_eq!(decode_mount_status(&record(returned, root)[..24]), None);
    }

    #[test]
    fn p5_core_28b_macos_a_folder_says_how_many_links_it_has() {
        // On APFS a folder has one link, whatever it holds: `fstat` counts
        // the subdirectories.
        let env = duscope_testkit::TestEnv::new();
        let dir = env.tmp_dir().join("folder");
        for sub in ["a", "b", "c"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let open = std::fs::File::open(&dir).unwrap();
        assert_eq!(folder_links(open.as_fd()).unwrap(), Some(1));
        // A record without the count says nothing.
        let record = |returned: u32, links: u32| {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&28_u32.to_ne_bytes());
            bytes.extend_from_slice(&[0; 8]);
            bytes.extend_from_slice(&returned.to_ne_bytes());
            bytes.extend_from_slice(&[0; 8]);
            bytes.extend_from_slice(&links.to_ne_bytes());
            bytes
        };
        let returned = libc::ATTR_DIR_LINKCOUNT;
        assert_eq!(decode_folder_links(&record(returned, 3)), Some(3));
        assert_eq!(decode_folder_links(&record(0, 3)), None);
        assert_eq!(decode_folder_links(&record(returned, 3)[..24]), None);
    }
}
