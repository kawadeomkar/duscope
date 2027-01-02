//! A checked walk's reads of its root and of the volumes it enters, through
//! descriptors (P5-SEC-07): the root's entry from the descriptor
//! [`CheckedDir::hold`](crate::CheckedDir::hold) opened, and each volume's
//! facts from a descriptor of a directory on it, never by path.

use std::io;
use std::os::fd::AsFd;
use std::path::Path;

use super::mounts::WalkTable;
use super::statx;
use crate::platform::posix::{self, unlink::HeldRoot};
use crate::{DirHandle, Entry, NameRef, VolumeInfo, WalkOptions};

/// The mount table of one checked walk ([`WalkTable`]): made empty when the
/// walk starts, filled by the read of its root's volume, and dropped, with
/// the descriptor it keeps, when the walk returns, so a later walk of the
/// same process reads its own. Nothing else is given it: `clean` and the
/// provider's own lookups read theirs. An unchecked walk reads no volume
/// through it, and asks it for the table's changes alone ([`mount_changes`]).
#[derive(Debug, Default)]
pub(crate) struct WalkMounts(WalkTable);

/// Whether no other mount is ever given the mount id `mnt_id`: the unique
/// ids `statx` gives from Linux 6.8 (`STATX_MNT_ID_UNIQUE`), which the kernel
/// numbers above every id of the other kind, an `int`.
fn is_unique(mnt_id: u64) -> bool {
    mnt_id > u64::from(i32::MAX.unsigned_abs())
}

/// A number that stays the same while the mount id `mnt_id` cannot have gone
/// to another mount: always for a unique id, and for one the kernel gives
/// again while the mount table has not changed ([`WalkTable::changes`]).
/// `None` where nothing says so: no mark of a change to be had, or no id
/// known (0).
pub(crate) fn mount_changes(mounts: &WalkMounts, mnt_id: u64) -> Option<u64> {
    match mnt_id {
        0 => None,
        id if is_unique(id) => Some(0),
        _ => mounts.0.changes(),
    }
}

/// Whether `read`, what was read of the mount `entry` is on at `path`,
/// answers for the entry's mount id: the table lists the mount with that id,
/// so it is not the one around an entry unmounted since it was listed, whose
/// id may be another mount's by then. The walk puts the entry's id in the
/// place of a provider's, so one that gives ids of its own (an in-memory
/// tree) is held to the entry's place and device. Anything read, and that
/// nothing could be, answers for a unique id.
pub(crate) fn answers_for(read: Option<&VolumeInfo>, entry: &Entry, path: &Path) -> bool {
    is_unique(entry.mnt_id)
        || read.is_some_and(|mount| {
            mount.mnt_id == entry.mnt_id || (mount.mount_point == path && mount.dev == entry.dev)
        })
}

/// The entry of the walk root `held`: the directory read through its own
/// descriptor (`statx` with `AT_EMPTY_PATH`; opening it triggered an
/// automount there, as the walk's open of a root by path does), anything
/// else by name in its directory, a link not followed. A kernel before 5.8
/// gives no mount id; the entry takes the one of the mount the kernel's
/// path of the descriptor lies on. Under the fallback provider
/// ([`WalkOptions::fallback`]), whose entries take their ids from the mount
/// table, the root asks for that kind alone (`STATX_MNT_ID`), so the walk
/// compares the root's id with its entries' of the same kind.
pub(crate) fn held_entry(held: &HeldRoot, opts: &WalkOptions) -> io::Result<Entry> {
    let name = NameRef::from(held.name());
    let mask = if opts.fallback {
        statx::mask(opts) & !libc::STATX_MNT_ID_UNIQUE
    } else {
        statx::mask(opts)
    };
    let stx = match held.dir_fd() {
        Some(dir) => statx::statx_fd(dir.as_fd(), mask)?,
        None => statx::statx_at(held.parent_fd(), &name, mask)?,
    };
    let mut entry = statx::entry(name, &stx, opts.attrs);
    if entry.mnt_id == 0 {
        entry.mnt_id = held_volume(&WalkMounts::default(), held).map_or(0, |volume| volume.mnt_id);
    }
    Ok(entry)
}

/// The volume of the walk root `held`, read through the root's descriptor
/// or, for a root that is not a directory, its directory's.
pub(crate) fn held_volume(mounts: &WalkMounts, held: &HeldRoot) -> io::Result<VolumeInfo> {
    match held.dir_fd() {
        Some(dir) => mounts.0.volume_of_fd(dir.as_fd()),
        None => mounts.0.volume_of_fd(held.parent_fd()),
    }
}

/// The volume of the directory `entry` of `dir`, which a checked walk
/// enters: read through a descriptor of it opened relative to `dir`'s, or
/// for a directory a followed link leads to by `target`, the path the link
/// resolved to (never through the link's name), and only when it is the
/// directory `entry` was read from; with `automount`, the root of what the
/// open mounted on an automount point.
pub(crate) fn checked_volume(
    mounts: &WalkMounts,
    dir: &DirHandle,
    entry: &Entry,
    target: Option<&std::path::Path>,
    automount: bool,
) -> io::Result<VolumeInfo> {
    let child = match target {
        Some(target) => posix::open_target(target, entry, automount)?,
        None => posix::open_child(dir, entry, automount)?,
    };
    mounts.0.volume_of_fd(child.as_fd())
}

/// The volume mounted at `entry`, a directory of `dir` on another mount,
/// before a checked walk decides whether to enter it: read relative to a
/// descriptor of `dir`, without triggering an automount
/// ([`WalkTable::mount_info_at`]).
pub(crate) fn checked_mount_info(
    mounts: &WalkMounts,
    dir: &DirHandle,
    entry: &Entry,
) -> io::Result<VolumeInfo> {
    let parent = posix::reopen(dir)?;
    mounts.0.mount_info_at(parent.as_fd(), &entry.name)
}
