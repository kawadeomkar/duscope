//! A checked walk's reads of its root and of the volumes it enters, through
//! descriptors (P5-SEC-07): the root's entry from the descriptor
//! [`CheckedDir::hold`](crate::CheckedDir::hold) opened, and each volume's
//! facts from a descriptor of a directory on it, never by path.

use std::io;
use std::os::fd::AsFd;

use super::ffi::AttrBuf;
use super::{stat, volume};
use crate::platform::posix::{self, unlink::HeldRoot};
use crate::{DirHandle, Entry, NameRef, VolumeInfo, WalkOptions};

/// The entry of the walk root `held`: the directory read through its own
/// descriptor (`getattrlistat` of `.`), anything else by name in its
/// directory, a link not followed.
pub(crate) fn held_entry(held: &HeldRoot, opts: &WalkOptions) -> io::Result<Entry> {
    let name = NameRef::from(held.name());
    let mut buf = AttrBuf::new(stat::BUFFER_BYTES);
    let mut attrs = true;
    let mut entry = match held.dir_fd() {
        Some(dir) => stat::entry_at(dir.as_fd(), &NameRef::new(b"."), opts, &mut buf, &mut attrs)?,
        None => stat::entry_at(held.parent_fd(), &name, opts, &mut buf, &mut attrs)?,
    };
    entry.name = name;
    Ok(entry)
}

/// The volume of the walk root `held`, read through the root's descriptor
/// or, for a root that is not a directory, its directory's.
pub(crate) fn held_volume(held: &HeldRoot) -> io::Result<VolumeInfo> {
    match held.dir_fd() {
        Some(dir) => volume::of_fd(dir.as_fd()),
        None => volume::of_fd(held.parent_fd()),
    }
}

/// The volume of the directory `name` of `dir`, which a checked walk enters:
/// read through a descriptor of it opened relative to `dir`'s.
pub(crate) fn checked_volume(dir: &DirHandle, name: &NameRef) -> io::Result<VolumeInfo> {
    let child = posix::open_child(dir, name)?;
    volume::of_fd(child.as_fd())
}

/// The volume mounted at `entry`, a directory of `dir` on another volume,
/// before a checked walk decides whether to enter it: the kernel's record of
/// the mount of its device, read without asking the volume or reading a path.
pub(crate) fn checked_mount_info(_dir: &DirHandle, entry: &Entry) -> io::Result<VolumeInfo> {
    volume::mount_info_of_dev(entry.dev)
}
