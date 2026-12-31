//! A checked walk's reads of its root and of the volumes it enters, through
//! descriptors (P5-SEC-07): the root's entry from the descriptor
//! [`CheckedDir::hold`](crate::CheckedDir::hold) opened, and each volume's
//! facts from a descriptor of a directory on it, never by path.

use std::io;
use std::os::fd::AsFd;

use super::ffi::AttrBuf;
use super::{bulk, stat, volume};
use crate::platform::posix::{self, unlink::HeldRoot};
use crate::{DirHandle, Entry, NameRef, VolumeInfo, WalkOptions};

/// The entry of the walk root `held`: the directory read through its own
/// descriptor (`fgetattrlist`, which needs no permission to search it),
/// anything else by name in its directory, a link not followed. Under the
/// fallback provider ([`WalkOptions::fallback`]), whose entries carry
/// `stat`'s device, the root is read with `stat` too (`fstat`, or `fstatat`
/// by name): on the System volume that device is the volume group's, where
/// `fgetattrlist` gives the volume's own. It is read on the thread that
/// starts the walk, which first forgets the volumes it learnt of in walks
/// before ([`bulk::forget_volumes`]), as `MacProvider::root` does for a
/// root read by path.
pub(crate) fn held_entry(held: &HeldRoot, opts: &WalkOptions) -> io::Result<Entry> {
    bulk::forget_volumes();
    let name = NameRef::from(held.name());
    if opts.fallback {
        let stat = match held.dir_fd() {
            Some(dir) => posix::fstat(dir.as_fd())?,
            None => posix::with_c_name(name.as_bytes(), |c_name| {
                posix::lstat_at(held.parent_fd(), c_name)
            })?,
        };
        return Ok(stat::from_stat(name, &stat, opts.attrs));
    }
    if let Some(dir) = held.dir_fd() {
        return stat::entry_of_fd(dir.as_fd(), name, opts);
    }
    let mut buf = AttrBuf::new(stat::BUFFER_BYTES);
    let mut entry = stat::entry_at(held.parent_fd(), &name, opts, &mut buf, &mut true)?;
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

/// The volume of the directory `entry` of `dir`, which a checked walk
/// enters: read through a descriptor of it opened relative to `dir`'s, or
/// for a directory a followed link leads to by `target`, the path the link
/// resolved to (never through the link's name), and only when it is the
/// directory `entry` was read from; with `automount`, the root of what the
/// open mounted on an automount point.
pub(crate) fn checked_volume(
    dir: &DirHandle,
    entry: &Entry,
    target: Option<&std::path::Path>,
    automount: bool,
) -> io::Result<VolumeInfo> {
    let child = match target {
        Some(target) => posix::open_target(target, entry, automount)?,
        None => posix::open_child(dir, entry, automount)?,
    };
    volume::of_fd(child.as_fd())
}

/// The volume mounted at `entry`, a directory of `dir` on another volume,
/// before a checked walk decides whether to enter it: the kernel's record of
/// the mount of its device, read without asking the volume or reading a path.
pub(crate) fn checked_mount_info(_dir: &DirHandle, entry: &Entry) -> io::Result<VolumeInfo> {
    volume::mount_info_of_dev(entry.dev)
}
