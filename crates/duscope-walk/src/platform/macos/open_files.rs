//! The files the scanning user's processes hold open for writing (P5-CORE-11,
//! DEV-214), or, for root, every process's. `FSEvents` reports a change to a
//! file's contents when the file is closed, not when it is written, so an
//! incremental rescan reads again the directory of each file still open for
//! writing. libproc lists them and opens no file: the processes of one
//! effective user, which takes no privilege, or for root every process
//! (`proc_listpids`), each one's descriptors (`PROC_PIDLISTFDS`), and each
//! vnode descriptor's open flags, volume, inode and path
//! (`PROC_PIDFDVNODEPATHINFO`). A process that exits, or a descriptor
//! closed, while they are read is passed over, as is a process the user may
//! not read.
//!
//! That path holds at most 1,023 bytes, and of a longer path only its last
//! names, which lead elsewhere or nowhere. So a file whose record may hold
//! such a tail is named by its volume and inode instead (`fsgetpath`),
//! whole up to 4,095 bytes; the record's path stands in where the volume
//! names none (a file removed since it was opened, a volume without ids).
//!
//! The kernel spells a path on the Data volume through its firmlinks
//! (`/Users/a/f`), where a walk that enters the volume at its mount point
//! reaches the file as `/System/Volumes/Data/Users/a/f`: both spellings are
//! given when both lie below the root, and the rescan keeps the one its
//! saved scan holds.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::{DATA_MOUNT, ffi, firmlinks};

/// The regular files below `under` that the processes of the user `uid`
/// hold open for writing, or, when `uid` is root (0), every process this
/// one may read: each once, in order.
pub(super) fn open_for_write(under: &Path, uid: u32) -> Vec<PathBuf> {
    let pids = match ffi::pids_for(uid) {
        Ok(pids) => pids,
        Err(e) => {
            log::debug!("cannot list the processes of user {uid}: {e}");
            return Vec::new();
        }
    };
    let vnode = u32::try_from(libc::PROX_FDTYPE_VNODE).unwrap_or(u32::MAX);
    let mut seen = HashSet::new();
    let mut found = BTreeSet::new();
    for pid in pids {
        let Ok(fds) = ffi::fds_of(pid) else {
            continue;
        };
        for fd in fds.iter().filter(|fd| fd.proc_fdtype == vnode) {
            let Ok(file) = ffi::vnode_fd(pid, fd.proc_fd) else {
                continue;
            };
            if file.open_flags & ffi::FWRITE == 0
                || file.vtype != ffi::VREG
                || !seen.insert((file.dev, file.ino))
            {
                continue;
            }
            for path in spellings(path_of(file)) {
                if path != under && path.starts_with(under) {
                    found.insert(path);
                }
            }
        }
    }
    found.into_iter().collect()
}

/// The shortest record that may be the tail of a longer path. The record
/// holds 1,023 bytes and a NUL; the kernel builds the path from its last
/// name up and leaves out, with every name above it, the first name that
/// does not fit whole, so a tail is longer than 1,023 bytes less that name
/// and its slash. A name takes at most 765 bytes: 255 UTF-16 units, the
/// most APFS and HFS+ take, of 3 UTF-8 bytes each. (A volume whose names
/// may be longer has no history a rescan replays, and is read whole.)
const TAIL_FROM: usize = 1_023 - 765;

/// The path of the open file `file`: the kernel's record when it is a whole
/// path, and otherwise the one its volume gives for the file's inode, or
/// again the record where the volume gives none.
fn path_of(file: ffi::VnodeFd) -> PathBuf {
    let path = if file.path.len() < TAIL_FROM {
        file.path
    } else {
        match ffi::path_by_id(file.fsid, file.ino) {
            Ok(path) if !path.is_empty() => path,
            _ => file.path,
        }
    };
    PathBuf::from(OsString::from_vec(path))
}

/// `path`, as the kernel builds it, and where it passes through a firmlink,
/// the same file below the Data volume's mount point.
fn spellings(path: PathBuf) -> Vec<PathBuf> {
    let data = firmlinks().iter().find_map(|link| {
        let rest = path.strip_prefix(&link.source).ok()?;
        Some(Path::new(DATA_MOUNT).join(&link.target).join(rest))
    });
    [Some(path), data].into_iter().flatten().collect()
}
