//! `clean --permanent`: removing an entry, or a directory and everything
//! under it, through descriptors, so that nothing swapped in after the plan
//! leads the removal outside what it was asked to remove.
//!
//! - **The way there.** [`CheckedDir::open`] opens `/`, then each component
//!   of the path relative to the one above with `O_NOFOLLOW | O_DIRECTORY`:
//!   a component replaced by a symbolic link fails the open rather than
//!   leading elsewhere. Each is opened as a path only on Linux (`O_PATH`)
//!   and for search only on macOS (`O_SEARCH`), which needs search
//!   permission alone, as a lookup by path does, so a directory that may be
//!   searched but not listed (mode 0711) is passed through; only a
//!   directory to be emptied is opened to read.
//! - **The entry.** [`unlink_checked`] and [`remove_dir_checked`] read the
//!   entry's device and inode through the parent's descriptor, without
//!   following a link, and remove nothing unless they are the expected ones.
//! - **Under a directory.** Each subdirectory is opened relative to its
//!   parent with `O_NOFOLLOW | O_DIRECTORY` and checked to be the directory
//!   just read; a symbolic link is removed as an entry, never followed.
//!   Directories are emptied depth first and removed bottom up with
//!   `AT_REMOVEDIR`.
//! - **Never across a mount.** A directory on another device is never
//!   entered, nor a mount point of the same device (a bind mount), which
//!   only Linux has: its `statx` flags one from 5.8. Where it does not
//!   (an older kernel, or no `statx`), each directory's mount is compared
//!   with its parent's through their descriptors once it is opened, and
//!   before anything in it is removed ([`MountCheck`]); a directory whose
//!   mount nothing can tell is never entered either. A directory on
//!   another device that is no mount's root, a btrfs subvolume, fails as
//!   one ([`RemoveError::Subvolume`]), not as a mount point.
//! - **Never under another link.** A folder with more than one hard link
//!   (HFS+, macOS) would be emptied under each, so each folder's own link
//!   count is read from its descriptor before anything in it is removed
//!   ([`RemoveError::Linked`]). Where its volume does not say, it is taken
//!   to have one.
//! - **What it frees.** Each removal adds the bytes on disk of each inode
//!   whose last link it removed, and of each directory, as `du` counts them.
//! - **What it holds.** For each directory it is in, a descriptor, the
//!   directory's name and the names in it left to remove, never a path, so
//!   its memory grows in proportion to the depth, as a walk's does. A path
//!   is built from the names only where one is named: in an error, and on
//!   Linux for the mount table.
//!
//! The first failure stops a removal; what was removed before it stays
//! removed.
//!
//! - **The Trash, on Linux.** [`rename_checked`] moves an entry the same
//!   way: through the descriptor of a directory [`CheckedDir::open`]
//!   reached, only when the entry is the expected one, into a directory
//!   open on a descriptor of its own, never replacing what is there.
//!   Linux renames by name only, so what was moved is read again at its
//!   new name and moved back when it is not the entry expected, or cannot
//!   be read.

use std::ffi::{CStr, OsStr};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::raw::c_int;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use crate::{NameRef, RemoveError, TrashError};

/// A directory opened to remove entries from: reached from `/` one
/// component at a time, each opened relative to the one above it without
/// following a symbolic link.
#[derive(Debug)]
pub struct CheckedDir {
    fd: OwnedFd,
    path: PathBuf,
    dev: u64,
}

impl CheckedDir {
    /// Opens the directory `path`, absolute and without `..`: `/`, then
    /// each component relative to the one above with `O_NOFOLLOW |
    /// O_DIRECTORY`, as a path only on Linux (`O_PATH`) and for search only
    /// on macOS (`O_SEARCH`), so that a directory on the way needs only
    /// search permission. Mounts on the way are crossed: it is the removal
    /// below that never crosses one.
    ///
    /// # Errors
    ///
    /// [`RemoveError::Changed`] when a component is gone or is no longer a
    /// directory (a symbolic link or a file in its place);
    /// [`RemoveError::Io`] when one cannot be opened, or the path is not
    /// absolute or holds `..`.
    pub fn open(path: &Path) -> Result<CheckedDir, RemoveError> {
        Self::walk(path, |_, _| Ok(()))
    }

    /// [`CheckedDir::open`], with the top directory of the filesystem the
    /// directory is on, the XDG Trash specification's `$topdir`: the
    /// highest directory on the way to it whose device is its own, held
    /// open from the same walk. The directory and its top are read from one
    /// chain of directories, none reached through a symbolic link, so a
    /// directory on the path swapped for a link afterwards changes neither.
    /// Each directory on the way costs one read of its status more than
    /// [`CheckedDir::open`].
    ///
    /// # Errors
    ///
    /// [`CheckedDir::open`]'s, and [`RemoveError::Io`] when a directory on
    /// the way cannot be read for its device.
    #[cfg(target_os = "linux")]
    pub(crate) fn open_with_top(path: &Path) -> Result<(CheckedDir, CheckedDir), RemoveError> {
        let mut top: Option<CheckedDir> = None;
        let dir = Self::walk(path, |fd, reached| {
            let io = |source| RemoveError::Io {
                path: reached.to_owned(),
                source,
            };
            let dev = stat_fd(fd).map_err(io)?.dev;
            if top.as_ref().is_none_or(|top| top.dev != dev) {
                top = Some(CheckedDir {
                    fd: fd.try_clone_to_owned().map_err(io)?,
                    path: reached.to_owned(),
                    dev,
                });
            }
            Ok(())
        })?;
        // `/` is on the way to every directory, so a top was held.
        let top = top.ok_or_else(|| RemoveError::Io {
            path: path.to_owned(),
            source: io::Error::other("no directory on the way"),
        })?;
        Ok((dir, top))
    }

    /// [`CheckedDir::open`], calling `each` with the descriptor and the
    /// path of every directory it opens on the way, `/` and the directory
    /// itself included, in order.
    fn walk(
        path: &Path,
        mut each: impl FnMut(BorrowedFd<'_>, &Path) -> Result<(), RemoveError>,
    ) -> Result<CheckedDir, RemoveError> {
        let invalid = || RemoveError::Io {
            path: path.to_owned(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "not an absolute path without ..",
            ),
        };
        let mut components = path.components();
        if components.next() != Some(Component::RootDir) {
            return Err(invalid());
        }
        // A removal holds a descriptor for each level it is down: the limit
        // a walk raises, raised.
        super::raise_nofile_limit();
        let mut reached = PathBuf::from("/");
        let mut fd =
            super::open_with(None, c"/", ON_THE_WAY).map_err(|source| RemoveError::Io {
                path: reached.clone(),
                source,
            })?;
        each(fd.as_fd(), &reached)?;
        for component in components {
            let Component::Normal(name) = component else {
                return Err(invalid());
            };
            reached.push(name);
            fd = open_at(fd.as_fd(), name.as_bytes(), &reached, ON_THE_WAY)
                .map_err(|e| classify(e, &reached))?;
            each(fd.as_fd(), &reached)?;
        }
        let dev = stat_fd(fd.as_fd())
            .map_err(|source| RemoveError::Io {
                path: reached.clone(),
                source,
            })?
            .dev;
        Ok(CheckedDir {
            fd,
            path: reached,
            dev,
        })
    }

    /// The directory's path, as opened.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The entry `name` in this directory, read through its descriptor
    /// without following a link (a symbolic link is reported as the link)
    /// nor triggering an automount: with [`CheckedDir::open`], what is at a
    /// path with no symbolic link in any of its components, at one instant.
    /// An MCP tool's live reads of the path it bound go through it.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] when `name` is not one name in the
    /// directory; otherwise the read's, [`io::ErrorKind::NotFound`] for an
    /// entry that is not there.
    pub fn stat(&self, name: &OsStr) -> io::Result<crate::EntryStat> {
        if !one_name(name.as_bytes()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not one name in the directory",
            ));
        }
        super::with_c_name(name.as_bytes(), |c_name| {
            entry_stat_at(self.fd.as_fd(), c_name)
        })
    }

    /// The regular file `name` in the directory, read whole, at most `cap`
    /// bytes, as [`read_regular`](crate::read_regular) reads one without
    /// following a link: opened from the directory's descriptor without
    /// following a link and without blocking, and checked through its own
    /// descriptor. What is read is the file in this directory, whatever its
    /// path leads to now.
    ///
    /// # Errors
    ///
    /// `InvalidInput` where `name` is not one name or the entry is not a
    /// regular file; `NotFound` where it is absent or a symbolic link;
    /// `IsADirectory`; `FileTooLarge` past `cap`; or the system's error.
    pub fn read(&self, name: &OsStr, cap: u64) -> io::Result<Vec<u8>> {
        let (file, len) = self.open_regular(name, cap)?;
        super::read_capped(file, len, cap)
    }

    /// Whether the directory holds a valid `CACHEDIR.TAG`, as
    /// [`cachedir_tag`](crate::cachedir_tag) reads one: a regular file, not
    /// a link, whose first 43 bytes are the signature, opened from the
    /// directory's descriptor. Nothing past the signature is read.
    pub fn cachedir_tag(&self) -> bool {
        use std::io::Read;

        let signature = super::CACHEDIR_SIGNATURE;
        let Ok((mut tag, len)) = self.open_regular(OsStr::new("CACHEDIR.TAG"), u64::MAX) else {
            return false;
        };
        let mut head = [0u8; 43];
        len >= signature.len() as u64 && tag.read_exact(&mut head).is_ok() && &head == signature
    }

    /// The directory `name` in this directory, opened relative to its
    /// descriptor as [`CheckedDir::open`] opens each directory on the way:
    /// with `open`, what is at a path with no symbolic link in any of its
    /// components, one name further down.
    ///
    /// `None` where nothing is there.
    ///
    /// # Errors
    ///
    /// [`RemoveError::Changed`] where a symbolic link or a file stands
    /// there; [`RemoveError::Io`] where `name` is not one name, or the
    /// directory cannot be opened.
    pub fn open_dir(&self, name: &OsStr) -> Result<Option<CheckedDir>, RemoveError> {
        let path = self.path.join(name);
        let io = |source| RemoveError::Io {
            path: path.clone(),
            source,
        };
        if !one_name(name.as_bytes()) {
            return Err(io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not one name in the directory",
            )));
        }
        let fd = match open_at(self.fd.as_fd(), name.as_bytes(), &path, ON_THE_WAY) {
            Ok(fd) => fd,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
            Err(e) => return Err(classify(e, &path)),
        };
        let dev = stat_fd(fd.as_fd()).map_err(io)?.dev;
        Ok(Some(CheckedDir { fd, path, dev }))
    }

    /// The directory `name` in this directory, made with mode 0700 (before
    /// the umask) where nothing is at the name, then opened as
    /// [`CheckedDir::open_dir`] opens one: never through a symbolic link.
    ///
    /// `None` where it went between the two.
    ///
    /// # Errors
    ///
    /// [`CheckedDir::open_dir`]'s, and [`RemoveError::Io`] where it cannot
    /// be made.
    #[cfg(target_os = "linux")]
    pub(crate) fn make_dir(&self, name: &OsStr) -> Result<Option<CheckedDir>, RemoveError> {
        let path = child_path(self, name)?;
        super::with_c_name(name.as_bytes(), |c_name| mkdir_at(self.fd.as_fd(), c_name))
            .map_err(|source| RemoveError::Io { path, source })?;
        self.open_dir(name)
    }

    /// `name` in this directory held open as the root of a walk that must
    /// read it and nothing else
    /// ([`WalkOptions::held_root`](crate::WalkOptions::held_root)): a
    /// directory is opened to read, relative to this directory's
    /// descriptor and without following a link, and the walk reads that
    /// descriptor; anything else (a file, a symbolic link) is read by name
    /// in this directory, through its descriptor. Whatever the path leads
    /// to once it is held, the walk reads the entry that was in this
    /// directory.
    ///
    /// # Errors
    ///
    /// `InvalidInput` where `name` is not one name; `NotFound` where nothing
    /// is there; otherwise the open's.
    pub fn hold(&self, name: &OsStr) -> io::Result<HeldRoot> {
        if !one_name(name.as_bytes()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not one name in the directory",
            ));
        }
        let parent = self.fd.try_clone()?;
        let dir = match super::with_c_name(name.as_bytes(), |c_name| {
            super::open_with(Some(self.fd.as_fd()), c_name, super::OPEN_DIR)
        }) {
            Ok(fd) => Some(std::sync::Arc::new(super::DirFd { fd, kept: false })),
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {
                // Not a directory: read by name, which must then not be one.
                super::with_c_name(name.as_bytes(), |c_name| {
                    super::lstat_at(self.fd.as_fd(), c_name)
                })?;
                None
            }
            Err(e) => return Err(e),
        };
        Ok(HeldRoot {
            parent,
            name: name.to_owned(),
            path: self.path.join(name),
            dir,
        })
    }

    /// The regular file `name` in the directory, opened without following a
    /// link nor blocking, and its length, at most `cap`.
    fn open_regular(&self, name: &OsStr, cap: u64) -> io::Result<(std::fs::File, u64)> {
        if !one_name(name.as_bytes()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not one name in the directory",
            ));
        }
        let flags =
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC;
        let fd = super::with_c_name(name.as_bytes(), |c_name| {
            super::open_with(Some(self.fd.as_fd()), c_name, flags)
        })
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => {
                io::Error::new(io::ErrorKind::NotFound, "a symbolic link, not followed")
            }
            _ => e,
        })?;
        let file = std::fs::File::from(fd);
        let meta = file.metadata()?;
        if meta.is_dir() {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        if meta.len() > cap {
            return Err(super::too_large(cap));
        }
        Ok((file, meta.len()))
    }

    /// The directory's descriptor, for search alone (`O_SEARCH`), or on
    /// Linux as a path only (`O_PATH`): the directory of `*at` calls.
    pub(crate) fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// The directory's device, read through its descriptor when it was
    /// opened.
    pub(crate) fn dev(&self) -> u64 {
        self.dev
    }

    /// Whether `name` in this directory, read there as `stat`, is a mount
    /// point, as [`is_mount_point`](crate::is_mount_point) tells one, with
    /// nothing read by path: its device against this directory's, read
    /// through the descriptor when it was opened, and on Linux the system's
    /// word read through the descriptor (`CheckedDir::mount_root`).
    pub fn mount_point(&self, name: &OsStr, stat: &crate::EntryStat) -> bool {
        crate::platform::checked_mount_point(self, name, stat)
    }

    /// The mount point nearest `name`, a directory in this one, at it or
    /// under it, in the system's mount table read now (`/proc/self/mountinfo`
    /// on Linux, `getfsstat(2)` on macOS), comparing whole components;
    /// `None` when the table lists none there. A move to the Trash renames a
    /// folder with any volume mounted inside it, which stays mounted in the
    /// Trash: `clean` refuses such a folder by this, which sees what a walk
    /// cannot (a mount under a directory it cannot read, a bind mount of the
    /// same device).
    ///
    /// The table lists mount points by their paths, so the directory is
    /// looked for by the path the system gives for this one's descriptor
    /// (`/proc/self/fd` on Linux, `F_GETPATH_NOFIRMLINK` on macOS), where it
    /// is now, whatever the path it was opened by leads to. On macOS a
    /// directory of the Data volume is looked for by both its paths
    /// (`/Users/a` and `/System/Volumes/Data/Users/a`), since a mount point
    /// is recorded by the one it was mounted at.
    ///
    /// # Errors
    ///
    /// When the directory's path or the table cannot be read, or the table
    /// lists no mount holding the directory, which leaves the mounts under it
    /// unknown.
    pub fn mount_point_under(&self, name: &OsStr) -> io::Result<Option<PathBuf>> {
        let dir = crate::platform::fd_path(self.fd.as_fd())?;
        crate::platform::mount_point_under(&dir.join(name))
    }

    /// Whether this directory's volume is mounted read-only (`fstatvfs`'s
    /// `ST_RDONLY`), read through its descriptor.
    ///
    /// # Errors
    ///
    /// The system's.
    pub fn read_only(&self) -> io::Result<bool> {
        super::fd_read_only(self.fd.as_fd())
    }

    /// Whether `name` in this directory is the root of a mount, or an
    /// automount point (the root of one once triggered), as the system
    /// tells it through this directory's descriptor: `statx`'s mount-root
    /// attribute, read without following a link or triggering an automount
    /// (Linux 5.8); else the entry's mount id against this directory's,
    /// from `name_to_handle_at` (2.6.39), as [`MountCheck`] compares two
    /// directories'; else the mount table, read now, which lists a mount
    /// point by its path. `None` where none of them answers, or the entry
    /// cannot be read.
    #[cfg(target_os = "linux")]
    pub(crate) fn mount_root(&self, name: &OsStr) -> Option<bool> {
        let path = child_path(self, name).ok()?;
        let up = self.fd.as_fd();
        let stat = super::with_c_name(name.as_bytes(), |c_name| stat_at(up, c_name)).ok()?;
        stat.mount.or_else(|| mount_root_unflagged(up, name, &path))
    }
}

/// A walk's root held open through descriptors ([`CheckedDir::hold`]): the
/// directory it names, opened, or for anything else its directory and its
/// name. A walk given it
/// ([`WalkOptions::held_root`](crate::WalkOptions::held_root)) reads its
/// root, the root's volume and the directory's entries through these
/// descriptors, and so cannot start anywhere else.
#[derive(Debug)]
pub struct HeldRoot {
    /// The directory holding the root.
    parent: OwnedFd,
    name: std::ffi::OsString,
    /// The root's path, as opened.
    path: PathBuf,
    /// The root's own descriptor, when it is a directory.
    dir: Option<std::sync::Arc<super::DirFd>>,
}

impl HeldRoot {
    /// The root's path, as its directory was opened.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the root was a directory when it was held.
    pub fn is_dir(&self) -> bool {
        self.dir.is_some()
    }

    /// The root as held, read through its descriptor (a directory) or by
    /// name in its directory (anything else), without following a link.
    ///
    /// # Errors
    ///
    /// The read's; `NotFound` where a root that was not a directory is gone.
    pub fn stat(&self) -> io::Result<crate::EntryStat> {
        match &self.dir {
            Some(dir) => fd_entry_stat(dir.as_fd()),
            None => super::with_c_name(self.name.as_bytes(), |c_name| {
                entry_stat_at(self.parent.as_fd(), c_name)
            }),
        }
    }

    /// Whether the root's volume is mounted read-only (`fstatvfs`'s
    /// `ST_RDONLY`), read through its descriptor (a directory) or its
    /// directory's (anything else).
    ///
    /// # Errors
    ///
    /// The system's.
    pub fn read_only(&self) -> io::Result<bool> {
        match &self.dir {
            Some(dir) => super::fd_read_only(dir.as_fd()),
            None => super::fd_read_only(self.parent.as_fd()),
        }
    }

    /// The descriptor of the directory holding the root.
    pub(crate) fn parent_fd(&self) -> BorrowedFd<'_> {
        self.parent.as_fd()
    }

    /// The root's name in its directory.
    pub(crate) fn name(&self) -> &OsStr {
        &self.name
    }

    /// The root's own descriptor, when it is a directory.
    pub(crate) fn dir_fd(&self) -> Option<std::sync::Arc<super::DirFd>> {
        self.dir.clone()
    }
}

/// The object open on `fd`, as [`CheckedDir::stat`] reports an entry.
pub(crate) fn fd_entry_stat(fd: BorrowedFd<'_>) -> io::Result<crate::EntryStat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is open for the borrow and `stat` is writable for one
    // `struct stat`.
    super::retry(|| unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) })?;
    // SAFETY: fstat succeeded, so it filled the struct.
    let stat = unsafe { stat.assume_init() };
    #[cfg(target_os = "linux")]
    let btime = None;
    #[cfg(not(target_os = "linux"))]
    let btime = Some(nanos(stat.st_birthtime, stat.st_birthtime_nsec));
    Ok(entry_stat(&stat, btime))
}

/// Whether `name`, at `path`, in the directory open on `up` is the root of
/// a mount, where `statx` did not say: its mount id against `up`'s, from
/// `name_to_handle_at`, as [`MountCheck`] compares two directories'; else
/// the mount table, read now, which lists a mount point by its path. `None`
/// where neither answers.
#[cfg(target_os = "linux")]
fn mount_root_unflagged(up: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Option<bool> {
    let ids = mount_id(up).and_then(|up_id| {
        super::with_c_name(name.as_bytes(), |c_name| mount_id_at(up, c_name, 0))
            .map(|id| (up_id, id))
    });
    if let Ok((up_id, id)) = ids {
        return Some(id != up_id);
    }
    mount_point_under(path)
        .ok()
        .map(|point| point.as_deref() == Some(path))
}

/// Why a removal does not enter the directory `name`, at `path`, in the
/// directory open on `up`, read there as `stat`: it is the root of a
/// mount, or on another device than `up`. [`RemoveError::Subvolume`] for
/// one on another device that is no mount's root, as
/// [`CheckedDir::mount_root`] tells it (`stat`'s mount-root attribute,
/// else the two mount ids, else the mount table): a btrfs subvolume.
/// [`RemoveError::Mount`] otherwise, and where nothing tells.
#[cfg(target_os = "linux")]
fn not_crossed(up: BorrowedFd<'_>, name: &OsStr, path: PathBuf, stat: &Stat) -> RemoveError {
    if stat.mount.or_else(|| mount_root_unflagged(up, name, &path)) == Some(false) {
        RemoveError::Subvolume { path }
    } else {
        RemoveError::Mount { path }
    }
}

/// Why a removal does not enter the directory at `path`: on macOS it is
/// another device's, and every mount there has a device of its own, so it
/// is a mount point ([`RemoveError::Mount`]).
#[cfg(not(target_os = "linux"))]
fn not_crossed(_up: BorrowedFd<'_>, _name: &OsStr, path: PathBuf, _stat: &Stat) -> RemoveError {
    RemoveError::Mount { path }
}

/// Removes `name`, any entry but a directory (a symbolic link itself, never
/// what it leads to), from `parent`, when its device and inode are
/// `expect`; adds to `freed` its bytes on disk when this was its last link.
///
/// # Errors
///
/// [`RemoveError::Changed`] when the entry is gone, is another device and
/// inode, or is a directory; [`RemoveError::Io`] when it cannot be removed.
pub fn unlink_checked(
    parent: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
    freed: &mut u64,
) -> Result<(), RemoveError> {
    let path = child_path(parent, name)?;
    let stat = checked(parent.fd.as_fd(), name.as_bytes(), &path, expect)?;
    if stat.dir {
        return Err(RemoveError::Changed { path });
    }
    #[cfg(test)]
    hook::step(&path);
    super::with_c_name(name.as_bytes(), |c_name| {
        remove_at(parent.fd.as_fd(), c_name, 0)
    })
    .map_err(|e| classify(e, &path))?;
    if stat.nlink <= 1 {
        *freed = freed.saturating_add(stat.bytes);
    }
    Ok(())
}

/// Removes the directory `name` and everything under it from `parent`,
/// when its device and inode are `expect`: depth first, through each
/// directory's descriptor, never through a symbolic link or into another
/// device or a mount point; adds to `freed` the bytes on disk of each inode
/// whose last link it removed and of each directory it removed, as it goes.
///
/// # Errors
///
/// [`RemoveError::Changed`] when the directory, or one under it, is gone or
/// is not what was just read of it; [`RemoveError::Mount`] for a mount
/// point or a directory of another device under it, which stays with every
/// directory above it, and [`RemoveError::Subvolume`] for one of another
/// device that is no mount's root (a btrfs subvolume), which stays too;
/// [`RemoveError::MountUnknown`] for a directory whose mount nothing can
/// tell, which is never entered either; [`RemoveError::Linked`] for a folder
/// with more than one hard link, which stays with everything in it and every
/// directory above it; [`RemoveError::Io`] when an entry cannot be read or
/// removed. What was removed before the failure stays removed.
pub fn remove_dir_checked(
    parent: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
    freed: &mut u64,
) -> Result<(), RemoveError> {
    let path = child_path(parent, name)?;
    let stat = checked(parent.fd.as_fd(), name.as_bytes(), &path, expect)?;
    if !stat.dir {
        return Err(RemoveError::Changed { path });
    }
    if stat.mount == Some(true) || stat.dev != parent.dev {
        return Err(not_crossed(parent.fd.as_fd(), name, path, &stat));
    }
    let fd = open_child(parent.fd.as_fd(), name.as_bytes(), &path)?;
    let opened = stat_fd(fd.as_fd()).map_err(|source| RemoveError::Io {
        path: path.clone(),
        source,
    })?;
    if opened.ident() != expect {
        return Err(RemoveError::Changed { path });
    }
    one_link(fd.as_fd(), &|| path.clone())?;
    // Before anything in it is removed: where nothing can tell whether it
    // is a mount point, nothing is.
    let mut mounts = MountCheck::default();
    let mnt = match stat.mount {
        Some(_) => None,
        None => mounts.check(parent.fd.as_fd(), &mut None, fd.as_fd(), &|| path.clone())?,
    };
    empty(fd, opened.dev, mnt, &path, &mut mounts, freed)?;
    super::with_c_name(name.as_bytes(), |c_name| {
        remove_at(parent.fd.as_fd(), c_name, libc::AT_REMOVEDIR)
    })
    .map_err(|e| classify(e, &path))?;
    *freed = freed.saturating_add(stat.bytes);
    Ok(())
}

/// Whether `name` in `parent` is the entry `expect`, read through
/// `parent`'s descriptor without following a link.
///
/// # Errors
///
/// [`RemoveError::Changed`] when the entry is gone or is another device and
/// inode; [`RemoveError::Io`] when it cannot be read, or `name` is not one
/// name in the directory.
#[cfg(target_os = "linux")]
pub(crate) fn check_entry(
    parent: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
) -> Result<(), RemoveError> {
    let path = child_path(parent, name)?;
    checked(parent.fd.as_fd(), name.as_bytes(), &path, expect).map(|_| ())
}

/// The Trash's error for a failure on the way to `path`, or at it.
pub(crate) fn not_moved(path: &Path, error: RemoveError) -> TrashError {
    match error {
        RemoveError::Changed { path } => TrashError::Changed { path },
        RemoveError::Io { path: at, source } => TrashError::Failed(format!(
            "cannot move {}: cannot read {}: {source}",
            path.display(),
            at.display()
        )),
        other => TrashError::Failed(format!("cannot move {}: {other}", path.display())),
    }
}

/// Why [`rename_checked`] did not move an entry.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub(crate) enum RenameError {
    /// The entry is gone or is not the one expected
    /// ([`RemoveError::Changed`]), or cannot be read, or its name is not
    /// one name in its directory ([`RemoveError::Io`]): nothing was moved,
    /// or what was moved in its place has been moved back.
    Entry(RemoveError),
    /// Something is at the target name: nothing was moved.
    Taken,
    /// What was moved was not the entry expected, and moving it back
    /// failed (its name taken again, most likely): it is at the target
    /// name.
    Stranded(io::Error),
    /// What was moved could not be read again at the target name (`read`:
    /// `ESTALE`, `EIO`), so whether it was the entry expected is not known:
    /// it was moved back, or, where moving it back failed (`back`), it is
    /// at the target name.
    Unread {
        read: io::Error,
        back: Option<io::Error>,
    },
    /// The system refused the rename, or the target name is not one name
    /// in its directory: nothing was moved.
    Io(io::Error),
}

/// Moves `name`, any entry (a symbolic link itself, never what it leads
/// to), from `parent` to `target_name` in the directory open on `target`,
/// when its device and inode are `expect`, never replacing what is at
/// `target_name`. Linux renames by name only, so another entry may take the
/// name between the check and the rename: what was moved is read again at
/// its new name through `target` and, when it is not the entry expected or
/// cannot be read, moved back, again replacing nothing.
///
/// The rename is `renameat2(2)` with `RENAME_NOREPLACE`. Where the
/// filesystem refuses the flag (`EINVAL`: NFS, 9p and Ceph always, FUSE
/// where the server has no `RENAME2`) or the kernel has no `renameat2`
/// (`ENOSYS`, before 3.15), the name is first read through `target` and,
/// when nothing is there, `renameat(2)` follows, as gnulib's `renameatu`
/// (coreutils' `mv -n`) and systemd's `rename_noreplace` do: a name taken
/// between the two is replaced, which only a writer of that directory can
/// bring about.
///
/// # Errors
///
/// [`RenameError::Entry`] when the entry is gone or is not `expect`:
/// nothing moved, or what moved was moved back; [`RenameError::Taken`]
/// when something is at `target_name`; [`RenameError::Stranded`] when what
/// moved was not `expect` and could not be moved back;
/// [`RenameError::Unread`] when what moved could not be read again: moved
/// back, or not where moving it back failed; [`RenameError::Io`] when the
/// system refuses the rename.
#[cfg(target_os = "linux")]
pub(crate) fn rename_checked(
    parent: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
    target: BorrowedFd<'_>,
    target_name: &OsStr,
) -> Result<(), RenameError> {
    let path = child_path(parent, name).map_err(RenameError::Entry)?;
    if !one_name(target_name.as_bytes()) {
        return Err(RenameError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not one name in the directory",
        )));
    }
    let from = (parent.fd.as_fd(), name.as_bytes());
    let to = (target, target_name.as_bytes());
    checked(from.0, from.1, &path, expect).map_err(RenameError::Entry)?;
    #[cfg(test)]
    hook::step(&path);
    match rename_noreplace(from, to) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => return Err(RenameError::Taken),
        // The entry gone, or the target's directory: the entry says which.
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
            return Err(match checked(from.0, from.1, &path, expect) {
                Ok(_) => RenameError::Io(e),
                Err(changed) => RenameError::Entry(changed),
            });
        }
        Err(e) => return Err(RenameError::Io(e)),
    }
    #[cfg(test)]
    hook::moved();
    // What cannot be read is moved back as another entry is: it may be the
    // entry expected, or another.
    let unread = match super::with_c_name(to.1, |c_name| stat_after_move(to.0, c_name)) {
        Ok(stat) if stat.ident() == expect => return Ok(()),
        Ok(_) => None,
        Err(e) => Some(e),
    };
    match (rename_noreplace(to, from), unread) {
        (Ok(()), None) => Err(RenameError::Entry(RemoveError::Changed { path })),
        (Ok(()), Some(read)) => Err(RenameError::Unread { read, back: None }),
        (Err(back), None) => Err(RenameError::Stranded(back)),
        (Err(back), Some(read)) => Err(RenameError::Unread {
            read,
            back: Some(back),
        }),
    }
}

/// What [`rename_checked`] moved, read again at its new name: `name` in the
/// directory open on `dir`.
#[cfg(target_os = "linux")]
fn stat_after_move(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<Stat> {
    #[cfg(test)]
    if let Some(errno) = hook::unread_after_move() {
        return Err(io::Error::from_raw_os_error(errno));
    }
    stat_at(dir, name)
}

/// Renames `from` to `to`, each the descriptor of a directory and a name in
/// it, never replacing what is at `to`; see [`rename_checked`].
#[cfg(target_os = "linux")]
fn rename_noreplace(from: (BorrowedFd<'_>, &[u8]), to: (BorrowedFd<'_>, &[u8])) -> io::Result<()> {
    super::with_c_name(from.1, |old| {
        super::with_c_name(to.1, |new| {
            match renameat2_noreplace(from.0, old, to.0, new) {
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
                    ) =>
                {
                    match super::lstat_at(to.0, new) {
                        Ok(_) => Err(io::Error::from_raw_os_error(libc::EEXIST)),
                        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                            renameat(from.0, old, to.0, new)
                        }
                        Err(e) => Err(e),
                    }
                }
                renamed => renamed,
            }
        })
    })
}

/// `renameat2(2)` of `old` in the directory open on `from` to `new` in the
/// one open on `to`, with `RENAME_NOREPLACE`.
#[cfg(target_os = "linux")]
fn renameat2_noreplace(
    from: BorrowedFd<'_>,
    old: &CStr,
    to: BorrowedFd<'_>,
    new: &CStr,
) -> io::Result<()> {
    #[cfg(test)]
    if hook::no_noreplace() {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    super::retry(|| {
        // The system call itself, as for statx: the musl that release
        // builds link statically may have no wrapper.
        // SAFETY: both descriptors are open for their borrows and both
        // names are NUL-terminated; the arguments are the system call's,
        // in its order.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                from.as_raw_fd(),
                old.as_ptr(),
                to.as_raw_fd(),
                new.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc == 0 { 0 } else { -1 }
    })
}

/// `renameat(2)` of `old` in the directory open on `from` to `new` in the
/// one open on `to`, replacing what is at `new`.
#[cfg(target_os = "linux")]
fn renameat(from: BorrowedFd<'_>, old: &CStr, to: BorrowedFd<'_>, new: &CStr) -> io::Result<()> {
    // SAFETY: both descriptors are open for their borrows and both names
    // are NUL-terminated.
    super::retry(|| unsafe {
        libc::renameat(from.as_raw_fd(), old.as_ptr(), to.as_raw_fd(), new.as_ptr())
    })
}

/// The mode a file [`create_at`] makes is given before the umask: read and
/// write for all, as `std::fs::File::create` asks.
#[cfg(target_os = "linux")]
const CREATE_MODE: libc::c_uint = 0o666;

/// The mode a file [`create_checked`] makes is given before the umask: read
/// and write for the owner alone.
const PRIVATE_MODE: libc::c_uint = 0o600;

/// The directory `name` in the directory open on `dir`, made with mode 0700
/// when missing, opened never through a symbolic link.
#[cfg(target_os = "linux")]
pub(crate) fn make_dir_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    mkdir_at(dir, name)?;
    super::open_at(Some(dir), name)
}

/// Makes the directory `name` in the directory open on `dir`, mode 0700
/// before the umask, where nothing is at the name: what is there already,
/// whatever it is, is left as it is.
#[cfg(target_os = "linux")]
fn mkdir_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
    // SAFETY: `dir` is open for the borrow and `name` is NUL-terminated;
    // mkdirat never follows a final symbolic link.
    match super::retry(|| unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) }) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Creates the file `name` in the directory open on `dir`, to write it:
/// only where nothing is at the name, not even a symbolic link
/// (`O_CREAT | O_EXCL`), so the name is this caller's alone.
#[cfg(target_os = "linux")]
pub(crate) fn create_at(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<std::fs::File> {
    create_in(dir, name, libc::O_WRONLY, CREATE_MODE)
}

/// Creates the file `name`, mode 0600 before the umask, in `parent`, to
/// read and write it: through `parent`'s descriptor, and only where nothing
/// is at the name, not even a symbolic link (`O_CREAT | O_EXCL`), so the
/// file is new and this caller's alone.
///
/// # Errors
///
/// [`io::ErrorKind::AlreadyExists`] when something is at the name;
/// [`io::ErrorKind::InvalidInput`] when `name` is not one name in the
/// directory; otherwise the open's error.
pub fn create_checked(parent: &CheckedDir, name: &OsStr) -> io::Result<std::fs::File> {
    if !one_name(name.as_bytes()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not one name in the directory",
        ));
    }
    create_in(parent.fd.as_fd(), name, libc::O_RDWR, PRIVATE_MODE)
}

/// Syncs `dir`'s own entries to the disk, through its descriptor. That
/// descriptor can only search on Linux (`O_PATH`), where it cannot be
/// synced, so the directory is opened again from it, as `.` with
/// `O_DIRECTORY`: never by its path.
///
/// # Errors
///
/// The open's error, or the sync's.
pub fn sync_checked(dir: &CheckedDir) -> io::Result<()> {
    let opened = super::open_at(Some(dir.fd.as_fd()), c".")?;
    super::place::sync_file(&std::fs::File::from(opened))
}

/// Creates the file `name`, `mode` before the umask, in the directory open
/// on `dir`, for `access` (`O_WRONLY` or `O_RDWR`), only where nothing is at
/// the name.
fn create_in(
    dir: BorrowedFd<'_>,
    name: &OsStr,
    access: libc::c_int,
    mode: libc::c_uint,
) -> io::Result<std::fs::File> {
    super::with_c_name(name.as_bytes(), |c_name| {
        // SAFETY: `dir` is open for the borrow and `c_name` is
        // NUL-terminated; with O_CREAT the mode is the third argument, an
        // unsigned int as the variadic call promotes a mode_t.
        super::parked(|| unsafe {
            libc::openat(
                dir.as_raw_fd(),
                c_name.as_ptr(),
                access | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
                mode,
            )
        })
    })
    .map(std::fs::File::from)
}

/// Removes `name`, not a directory, from the directory open on `dir`.
#[cfg(target_os = "linux")]
pub(crate) fn unlink_at(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<()> {
    super::with_c_name(name.as_bytes(), |c_name| remove_at(dir, c_name, 0))
}

/// A directory being emptied: its descriptor, its device, its mount id
/// once read ([`MountCheck`]), the names left to remove, and its own name
/// in the directory above (none for the directory [`remove_dir_checked`]
/// removes itself). No path: [`path_at`] builds one from the names on the
/// stack where one is named.
struct Level {
    fd: OwnedFd,
    dev: u64,
    mnt: Option<u64>,
    bytes: u64,
    names: std::vec::IntoIter<NameRef>,
    name: Option<NameRef>,
}

/// The path of `entry` in the directory at the top of `stack`, or of that
/// directory without one: `base`, the path of the directory at the bottom
/// of the stack, joined with the name of each level above it, then with
/// `entry`.
fn path_at(base: &Path, stack: &[Level], entry: Option<&OsStr>) -> PathBuf {
    let names = || {
        stack
            .iter()
            .filter_map(|level| level.name.as_ref().map(NameRef::as_os_str))
            .chain(entry)
    };
    let len = names().fold(base.as_os_str().len(), |len, name| len + 1 + name.len());
    let mut path = PathBuf::with_capacity(len);
    path.push(base);
    for name in names() {
        path.push(name);
    }
    path
}

/// Removes everything in the directory open on `fd`, at `path` on device
/// `dev` (on the mount `mnt`, when its id was read), depth first with a
/// stack rather than recursion, so a deep tree costs a descriptor a level
/// and no stack frames. Each directory's names are read whole before any
/// is removed: a listing read while entries go may skip some.
///
/// A level holds its name, not its path, so the removal's memory grows in
/// proportion to its depth (and to the names its directories hold); a path
/// is built from the names on the stack only where one is named: in an
/// error, for the mount table ([`MountCheck`]), and for a test's hook.
fn empty(
    fd: OwnedFd,
    dev: u64,
    mnt: Option<u64>,
    path: &Path,
    mounts: &mut MountCheck,
    freed: &mut u64,
) -> Result<(), RemoveError> {
    let names = list(fd.as_fd(), &|| path.to_owned())?;
    let mut stack = vec![Level {
        fd,
        dev,
        mnt,
        bytes: 0,
        names: names.into_iter(),
        name: None,
    }];
    loop {
        let Some(level) = stack.last_mut() else {
            return Ok(());
        };
        let Some(name) = level.names.next() else {
            // Emptied: remove it from the directory above, after closing it.
            let Some(done) = stack.pop() else {
                return Ok(());
            };
            let (Some(up), Some(name)) = (stack.last(), done.name) else {
                return Ok(());
            };
            drop(done.fd);
            match super::with_c_name(name.as_bytes(), |c_name| {
                remove_at(up.fd.as_fd(), c_name, libc::AT_REMOVEDIR)
            }) {
                Ok(()) => *freed = freed.saturating_add(done.bytes),
                // Removed meanwhile by someone else: gone either way.
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
                Err(e) => return Err(classify(e, &path_at(path, &stack, Some(name.as_os_str())))),
            }
            continue;
        };
        let Some(level) = stack.last() else {
            return Ok(());
        };
        let up = level.fd.as_fd();
        let child = || path_at(path, &stack, Some(name.as_os_str()));
        let stat = match super::with_c_name(name.as_bytes(), |c_name| stat_at(up, c_name)) {
            Ok(stat) => stat,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => continue,
            Err(source) => {
                return Err(RemoveError::Io {
                    path: child(),
                    source,
                });
            }
        };
        if stat.dir {
            if stat.mount == Some(true) || stat.dev != level.dev {
                return Err(not_crossed(up, name.as_os_str(), child(), &stat));
            }
            #[cfg(test)]
            hook::step_with(&child);
            let fd = match super::with_c_name(name.as_bytes(), |c_name| {
                super::open_with(Some(up), c_name, super::OPEN_DIR)
            }) {
                Ok(fd) => fd,
                // Removed meanwhile by someone else: gone either way.
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => continue,
                Err(e) => return Err(classify(e, &child())),
            };
            let opened = stat_fd(fd.as_fd()).map_err(|source| RemoveError::Io {
                path: child(),
                source,
            })?;
            if opened.ident() != stat.ident() {
                return Err(RemoveError::Changed { path: child() });
            }
            one_link(fd.as_fd(), &child)?;
            let mut up_mnt = level.mnt;
            let mnt = match stat.mount {
                Some(_) => None,
                None => mounts.check(up, &mut up_mnt, fd.as_fd(), &child)?,
            };
            let names = list(fd.as_fd(), &child)?;
            if let Some(level) = stack.last_mut() {
                level.mnt = up_mnt;
            }
            stack.push(Level {
                fd,
                dev: opened.dev,
                mnt,
                bytes: opened.bytes,
                names: names.into_iter(),
                name: Some(name),
            });
        } else {
            #[cfg(test)]
            hook::step_with(&child);
            match super::with_c_name(name.as_bytes(), |c_name| remove_at(up, c_name, 0)) {
                Ok(()) if stat.nlink <= 1 => *freed = freed.saturating_add(stat.bytes),
                Ok(()) => {}
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
                Err(e) => return Err(classify(e, &child())),
            }
        }
    }
}

/// Fails with [`RemoveError::Linked`] where the folder open on `fd`, at the
/// path `path` builds, has more than one hard link: what it holds is under
/// its other links too.
fn one_link(fd: BorrowedFd<'_>, path: &dyn Fn() -> PathBuf) -> Result<(), RemoveError> {
    match crate::platform::folder_links(fd) {
        Ok(Some(links)) if links > 1 => Err(RemoveError::Linked { path: path() }),
        Ok(_) => Ok(()),
        Err(source) => Err(RemoveError::Io {
            path: path(),
            source,
        }),
    }
}

/// The names in the directory open on `fd`, at the path `path` builds.
fn list(fd: BorrowedFd<'_>, path: &dyn Fn() -> PathBuf) -> Result<Vec<NameRef>, RemoveError> {
    super::list_names(fd).map_err(|source| RemoveError::Io {
        path: path(),
        source,
    })
}

/// `parent`'s path joined with `name`, which must be one component: a name
/// with a `/`, or `.` or `..`, would reach past `parent`.
fn child_path(parent: &CheckedDir, name: &OsStr) -> Result<PathBuf, RemoveError> {
    if !one_name(name.as_bytes()) {
        return Err(RemoveError::Io {
            path: parent.path.join(name),
            source: io::Error::new(io::ErrorKind::InvalidInput, "not one name in the directory"),
        });
    }
    Ok(parent.path.join(name))
}

/// Whether `name` is one name in a directory: not empty, not `.` or `..`,
/// and without a `/`.
fn one_name(name: &[u8]) -> bool {
    !name.is_empty() && name != b"." && name != b".." && !name.contains(&b'/')
}

/// What is at `name` in the directory open on `dir`, read without
/// following a link, when its device and inode are `expect`.
fn checked(
    dir: BorrowedFd<'_>,
    name: &[u8],
    path: &Path,
    expect: (u64, u64),
) -> Result<Stat, RemoveError> {
    let stat =
        super::with_c_name(name, |c_name| stat_at(dir, c_name)).map_err(|e| classify(e, path))?;
    if stat.ident() != expect {
        return Err(RemoveError::Changed {
            path: path.to_owned(),
        });
    }
    Ok(stat)
}

/// How [`CheckedDir::open`] opens each directory on the way to an entry:
/// never through a symbolic link, and on Linux as a path only (`O_PATH`).
/// Such a descriptor asks for search permission on the directory above and
/// none on the directory itself, as a lookup by path does, so a directory
/// that may be searched but not listed (mode 0711) is passed through. It
/// serves only as the directory of `*at` calls (`openat`, `fstatat` and
/// `statx`, `renameat2`, `unlinkat`), `statx` and `fstat` of itself, and
/// `name_to_handle_at` with `AT_EMPTY_PATH`, which all take one; a
/// directory to be emptied is opened to read ([`open_child`]).
#[cfg(target_os = "linux")]
const ON_THE_WAY: c_int = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// How [`CheckedDir::open`] opens each directory on the way to an entry:
/// never through a symbolic link, and on macOS for search only (`O_SEARCH`,
/// from macOS 13). Such a descriptor asks for search permission on the
/// directory itself and the one above, and none to read it, as a lookup by
/// path does, so a directory that may be searched but not listed (mode
/// 0711) is passed through. It cannot be listed (`EBADF`), and serves only
/// as the directory of `*at` calls (`openat`, `fstatat`, `unlinkat`) and
/// `fstat` of itself; a directory to be emptied is opened to read
/// ([`open_child`]).
///
/// macOS 11 and 12 have no `O_SEARCH`: their `open` takes `O_EXEC`'s bit
/// (0x40000000) as no flag, neither refused nor honoured (xnu-7195 and
/// xnu-8020, `bsd/sys/fcntl.h` defines no `O_EXEC`; `open1` takes
/// `FFLAGS(oflags)`, `FREAD` for a mode of 0, and `FMASK` drops the bit),
/// so each directory on the way is opened to read: it then needs read
/// permission, and a 0711 directory stops the descent (`EACCES`), as
/// docs/limits.md says. Nothing else differs: such a descriptor serves the
/// same `*at` calls.
#[cfg(not(target_os = "linux"))]
const ON_THE_WAY: c_int = libc::O_SEARCH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Opens the directory `name`, at `path`, in the directory open on `dir`,
/// to read it, never through a symbolic link.
fn open_child(dir: BorrowedFd<'_>, name: &[u8], path: &Path) -> Result<OwnedFd, RemoveError> {
    open_at(dir, name, path, super::OPEN_DIR).map_err(|e| classify(e, path))
}

/// Opens the directory `name`, at `path`, in the directory open on `dir`
/// with `flags`, which hold `O_NOFOLLOW | O_DIRECTORY`.
fn open_at(dir: BorrowedFd<'_>, name: &[u8], path: &Path, flags: c_int) -> io::Result<OwnedFd> {
    #[cfg(test)]
    hook::step(path);
    #[cfg(not(test))]
    let _ = path;
    super::with_c_name(name, |c_name| super::open_with(Some(dir), c_name, flags))
}

/// An error at `path`: [`RemoveError::Changed`] when what is there is gone
/// or of another kind than it was (`ENOENT`; `ELOOP` or `ENOTDIR` where a
/// directory was expected; `EISDIR` where it was not), else
/// [`RemoveError::Io`].
fn classify(error: io::Error, path: &Path) -> RemoveError {
    match error.raw_os_error() {
        Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR | libc::EISDIR) => RemoveError::Changed {
            path: path.to_owned(),
        },
        _ => RemoveError::Io {
            path: path.to_owned(),
            source: error,
        },
    }
}

/// `unlinkat(2)` of `name` in the directory open on `dir`.
fn remove_at(dir: BorrowedFd<'_>, name: &CStr, flags: c_int) -> io::Result<()> {
    // SAFETY: `dir` is open for the borrow and `name` is NUL-terminated;
    // unlinkat never follows a final symbolic link.
    super::retry(|| unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) })
}

/// What a removal reads of an entry.
#[derive(Debug, Clone, Copy)]
struct Stat {
    dev: u64,
    ino: u64,
    dir: bool,
    nlink: u64,
    /// Bytes on disk, `st_blocks` × 512, as `du` counts them.
    bytes: u64,
    /// Whether it is a mount point or an automount point, where the read
    /// says (Linux's `statx` from 5.8; an automount point from its first
    /// version): one is never entered, whatever its device. `None` where
    /// it does not say (`statx` before 5.8, `fstatat`, macOS's `lstat`):
    /// a directory is then entered only once [`MountCheck`] has found it
    /// on its parent's mount.
    mount: Option<bool>,
}

impl Stat {
    fn ident(&self) -> (u64, u64) {
        (self.dev, self.ino)
    }

    fn from_stat(stat: &libc::stat) -> Stat {
        // `st_nlink` is 16-bit on macOS, 64-bit on x86_64 Linux and 32-bit
        // on aarch64 Linux.
        #[allow(clippy::useless_conversion)]
        let nlink = u64::from(stat.st_nlink);
        Stat {
            dev: dev_of(stat.st_dev),
            ino: stat.st_ino,
            dir: stat.st_mode & libc::S_IFMT == libc::S_IFDIR,
            nlink,
            bytes: u64::try_from(stat.st_blocks)
                .unwrap_or(0)
                .saturating_mul(512),
            mount: None,
        }
    }
}

/// A `dev_t` as `std::os::unix::fs::MetadataExt::dev` reports it, so it
/// compares with a plan's: macOS's signed 32-bit value, sign-extended.
#[cfg(target_os = "macos")]
fn dev_of(dev: libc::dev_t) -> u64 {
    i64::from(dev).cast_unsigned()
}

/// A `dev_t` as `std::os::unix::fs::MetadataExt::dev` reports it.
#[cfg(not(target_os = "macos"))]
fn dev_of(dev: libc::dev_t) -> u64 {
    dev
}

/// The device and inode of what is open on `fd`, the device as
/// [`CheckedDir::stat`] reports it.
pub(crate) fn fd_ident(fd: BorrowedFd<'_>) -> io::Result<(u64, u64)> {
    fstat(fd).map(|stat| stat.ident())
}

/// `fstat(2)` of the descriptor `fd`.
fn fstat(fd: BorrowedFd<'_>) -> io::Result<Stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is open for the borrow and `stat` is writable for one
    // `struct stat`.
    super::retry(|| unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) })?;
    // SAFETY: fstat succeeded, so it filled the struct.
    Ok(Stat::from_stat(&unsafe { stat.assume_init() }))
}

/// `name` in the directory open on `dir`, not following a final link.
#[cfg(not(target_os = "linux"))]
fn stat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<Stat> {
    super::lstat_at(dir, name).map(|stat| Stat::from_stat(&stat))
}

/// The directory open on `fd`.
#[cfg(not(target_os = "linux"))]
fn stat_fd(fd: BorrowedFd<'_>) -> io::Result<Stat> {
    fstat(fd)
}

/// The kind `st_mode` names.
// `mode_t` is narrower on macOS than on Linux.
#[allow(clippy::useless_conversion)]
fn kind_of(mode: u32) -> crate::Kind {
    match mode & u32::from(libc::S_IFMT) {
        m if m == u32::from(libc::S_IFDIR) => crate::Kind::Dir,
        m if m == u32::from(libc::S_IFREG) => crate::Kind::File,
        m if m == u32::from(libc::S_IFLNK) => crate::Kind::Symlink,
        m if m == u32::from(libc::S_IFSOCK) => crate::Kind::Socket,
        m if m == u32::from(libc::S_IFIFO) => crate::Kind::Fifo,
        m if m == u32::from(libc::S_IFCHR) => crate::Kind::Char,
        m if m == u32::from(libc::S_IFBLK) => crate::Kind::Block,
        _ => crate::Kind::Unknown,
    }
}

/// Unix nanoseconds from seconds and nanoseconds.
fn nanos(secs: i64, nsec: i64) -> i64 {
    secs.saturating_mul(1_000_000_000).saturating_add(nsec)
}

/// `stat` as [`CheckedDir::stat`] reports it, with `btime_ns`.
// `st_nlink` and `st_mode` are narrower on macOS than on Linux.
#[allow(clippy::useless_conversion)]
fn entry_stat(stat: &libc::stat, btime_ns: Option<i64>) -> crate::EntryStat {
    let mode = u32::from(stat.st_mode);
    crate::EntryStat {
        dev: dev_of(stat.st_dev),
        ino: stat.st_ino,
        kind: kind_of(mode),
        mode,
        nlink: u64::from(stat.st_nlink),
        uid: stat.st_uid,
        gid: stat.st_gid,
        size: u64::try_from(stat.st_size).unwrap_or(0),
        blocks: u64::try_from(stat.st_blocks).unwrap_or(0),
        atime_ns: nanos(stat.st_atime, stat.st_atime_nsec),
        mtime_ns: nanos(stat.st_mtime, stat.st_mtime_nsec),
        ctime_ns: nanos(stat.st_ctime, stat.st_ctime_nsec),
        btime_ns,
    }
}

/// `name` in the directory open on `dir`, as [`CheckedDir::stat`] reads
/// it: `fstatat` without following a final link, its creation time from
/// `st_birthtime`.
#[cfg(not(target_os = "linux"))]
fn entry_stat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<crate::EntryStat> {
    let stat = super::lstat_at(dir, name)?;
    let btime = nanos(stat.st_birthtime, stat.st_birthtime_nsec);
    Ok(entry_stat(&stat, Some(btime)))
}

/// `name` in the directory open on `dir`, as [`CheckedDir::stat`] reads
/// it: `statx` without following a final link nor triggering an
/// automount, for the creation time where the filesystem records it;
/// `fstatat`, without one, on a kernel without `statx`.
#[cfg(target_os = "linux")]
fn entry_stat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<crate::EntryStat> {
    const MASK: u32 = libc::STATX_BASIC_STATS | libc::STATX_BTIME;
    let mut buf = std::mem::MaybeUninit::<libc::statx>::uninit();
    loop {
        // The system call itself, as `statx` above makes it.
        // SAFETY: `dir` is open for the borrow, `name` is NUL-terminated,
        // and `buf` is writable for one statx; the arguments are the system
        // call's, in its order.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_statx,
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT,
                MASK,
                buf.as_mut_ptr(),
            )
        };
        if rc == 0 {
            // SAFETY: statx succeeded, so it filled the struct.
            let stx = unsafe { buf.assume_init() };
            let time = |t: libc::statx_timestamp| nanos(t.tv_sec, i64::from(t.tv_nsec));
            let mode = u32::from(stx.stx_mode);
            return Ok(crate::EntryStat {
                dev: libc::makedev(stx.stx_dev_major, stx.stx_dev_minor),
                ino: stx.stx_ino,
                kind: kind_of(mode),
                mode,
                nlink: u64::from(stx.stx_nlink),
                uid: stx.stx_uid,
                gid: stx.stx_gid,
                size: stx.stx_size,
                blocks: stx.stx_blocks,
                atime_ns: time(stx.stx_atime),
                mtime_ns: time(stx.stx_mtime),
                ctime_ns: time(stx.stx_ctime),
                btime_ns: (stx.stx_mask & libc::STATX_BTIME != 0).then(|| time(stx.stx_btime)),
            });
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::ENOSYS) => {
                return super::lstat_at(dir, name).map(|stat| entry_stat(&stat, None));
            }
            _ => return Err(error),
        }
    }
}

/// `name` in the directory open on `dir`, not following a final link nor
/// triggering an automount: `statx`, for the mount-root attribute (5.8) that
/// tells a bind mount of the same device, which `st_dev` cannot; `fstatat`
/// on a kernel without `statx`.
#[cfg(target_os = "linux")]
fn stat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<Stat> {
    match statx(dir, name, libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT) {
        Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => {
            super::lstat_at(dir, name).map(|stat| Stat::from_stat(&stat))
        }
        read => read,
    }
}

/// The directory open on `fd`.
#[cfg(target_os = "linux")]
fn stat_fd(fd: BorrowedFd<'_>) -> io::Result<Stat> {
    match statx(fd, c"", libc::AT_EMPTY_PATH) {
        Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => fstat(fd),
        read => read,
    }
}

/// `statx(2)` of `name` relative to `dir` with `flags`.
#[cfg(target_os = "linux")]
fn statx(dir: BorrowedFd<'_>, name: &CStr, flags: c_int) -> io::Result<Stat> {
    const MASK: u32 = libc::STATX_TYPE | libc::STATX_INO | libc::STATX_NLINK | libc::STATX_BLOCKS;
    #[cfg(test)]
    let kernel = hook::kernel();
    #[cfg(test)]
    if kernel.no_statx {
        return Err(io::Error::from_raw_os_error(libc::ENOSYS));
    }
    let mut buf = std::mem::MaybeUninit::<libc::statx>::uninit();
    loop {
        // The system call itself, as the provider makes it: the musl that
        // release builds link statically has no wrapper.
        // SAFETY: `dir` is open for the borrow, `name` is NUL-terminated,
        // and `buf` is writable for one statx; the arguments are the system
        // call's, in its order.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_statx,
                dir.as_raw_fd(),
                name.as_ptr(),
                flags,
                MASK,
                buf.as_mut_ptr(),
            )
        };
        if rc == 0 {
            // SAFETY: statx succeeded, so it filled the struct.
            #[cfg_attr(not(test), allow(unused_mut))]
            let mut stx = unsafe { buf.assume_init() };
            // Before 5.8 the mask holds neither bit.
            #[cfg(test)]
            if kernel.no_mount_root {
                stx.stx_attributes_mask &= !u64::from(
                    (libc::STATX_ATTR_MOUNT_ROOT | libc::STATX_ATTR_AUTOMOUNT).cast_unsigned(),
                );
            }
            let bit = |attribute: c_int| u64::from(attribute.cast_unsigned());
            let set = |attribute: c_int| stx.stx_attributes & bit(attribute) != 0;
            // The kernel flags an automount point from statx's first version
            // (4.11), though it puts the bit in the mask only from 5.13, and
            // a mount root from 5.8, the bit in the mask with it: before, an
            // unflagged directory may be either.
            let mount = if set(libc::STATX_ATTR_AUTOMOUNT) {
                Some(true)
            } else if stx.stx_attributes_mask & bit(libc::STATX_ATTR_MOUNT_ROOT) != 0 {
                Some(set(libc::STATX_ATTR_MOUNT_ROOT))
            } else {
                None
            };
            return Ok(Stat {
                dev: libc::makedev(stx.stx_dev_major, stx.stx_dev_minor),
                ino: stx.stx_ino,
                dir: u32::from(stx.stx_mode) & libc::S_IFMT == libc::S_IFDIR,
                nlink: u64::from(stx.stx_nlink),
                bytes: stx.stx_blocks.saturating_mul(512),
                mount,
            });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// How a removal tells whether a directory it has just opened is a mount
/// point of its parent's device (a bind mount), where `statx` did not say.
///
/// Linux, in order:
/// - **The descriptors' mounts.** `name_to_handle_at(2)` names the mount
///   a descriptor is on (Linux 2.6.39): the directory is on its parent's
///   mount, or it is a mount point. The answer is the descriptor's own,
///   so no mount made meanwhile can change it.
/// - **The mount table.** Where that call fails (a filesystem without file
///   handles before 6.5, a sandbox that refuses the call), the process's
///   mount table (`/proc/self/mountinfo`), read once for the directory:
///   a mount point listed at it or under it fails the removal before
///   anything there is removed, and none listed lets the walk go on under
///   it without asking again.
/// - **Neither.** The directory is never entered:
///   [`RemoveError::MountUnknown`].
#[derive(Debug, Default)]
struct MountCheck {
    /// A directory the mount table held no mount point at or under when it
    /// was read: what is under it is on its mount.
    #[cfg(target_os = "linux")]
    clear: Option<PathBuf>,
}

#[cfg(target_os = "linux")]
impl MountCheck {
    /// Whether the directory open on `fd`, at the path `path` builds, just
    /// opened in the directory open on `up`, is on `up`'s mount: its mount
    /// id when it is and the ids were read (`up`'s kept in `up_mnt`), for
    /// the directories under it to compare with. The path is built only
    /// where the mount table is read, or has been, or an error names it.
    ///
    /// # Errors
    ///
    /// [`RemoveError::Mount`] when it is a mount point, or the mount table
    /// lists one at it or under it; [`RemoveError::MountUnknown`] when
    /// neither the descriptors nor the mount table can tell.
    fn check(
        &mut self,
        up: BorrowedFd<'_>,
        up_mnt: &mut Option<u64>,
        fd: BorrowedFd<'_>,
        path: &dyn Fn() -> PathBuf,
    ) -> Result<Option<u64>, RemoveError> {
        if self
            .clear
            .as_deref()
            .is_some_and(|clear| path().starts_with(clear))
        {
            return Ok(None);
        }
        let up_id = match *up_mnt {
            Some(id) => Ok(id),
            None => mount_id(up),
        };
        if let Ok((up_id, id)) = up_id.and_then(|up_id| Ok((up_id, mount_id(fd)?))) {
            *up_mnt = Some(up_id);
            return if id == up_id {
                Ok(Some(id))
            } else {
                Err(RemoveError::Mount { path: path() })
            };
        }
        let path = path();
        match mount_point_under(&path) {
            Ok(Some(point)) => Err(RemoveError::Mount { path: point }),
            Ok(None) => {
                self.clear = Some(path);
                Ok(None)
            }
            Err(source) => Err(RemoveError::MountUnknown { path, source }),
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl MountCheck {
    /// Whether the directory just opened is on its parent's mount: on
    /// macOS, always, once its device is its parent's. Every mount there
    /// has a device of its own (its own `f_fsid`, which its entries'
    /// `st_dev` reports, nullfs's included), and there are no bind mounts.
    #[allow(clippy::unnecessary_wraps, clippy::unused_self)]
    fn check(
        &mut self,
        _up: BorrowedFd<'_>,
        _up_mnt: &mut Option<u64>,
        _fd: BorrowedFd<'_>,
        _path: &dyn Fn() -> PathBuf,
    ) -> Result<Option<u64>, RemoveError> {
        Ok(None)
    }
}

/// The id of the mount the descriptor `fd` is on, as `name_to_handle_at(2)`
/// gives it beside a handle (since Linux 2.6.39; the id mountinfo lists).
/// Fails where the call is refused (a seccomp sandbox) or the filesystem
/// has no file handles (`EOPNOTSUPP`, before Linux 6.5).
#[cfg(target_os = "linux")]
fn mount_id(fd: BorrowedFd<'_>) -> io::Result<u64> {
    mount_id_at(fd, c"", libc::AT_EMPTY_PATH)
}

/// The id of the mount `name` in the directory open on `dir` is on, as
/// [`mount_id`] reads it, with `flags`: `AT_EMPTY_PATH` and an empty name
/// for `dir` itself; none for an entry in it, which is then read without
/// following a final symbolic link or triggering an automount.
#[cfg(target_os = "linux")]
fn mount_id_at(dir: BorrowedFd<'_>, name: &CStr, flags: c_int) -> io::Result<u64> {
    /// `struct file_handle` with room for the longest handle,
    /// `MAX_HANDLE_SZ`.
    #[repr(C)]
    struct Handle {
        bytes: u32,
        kind: c_int,
        data: [u8; 128],
    }
    #[cfg(test)]
    if hook::kernel().no_handles {
        return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP));
    }
    let mut handle = Handle {
        bytes: 128,
        kind: 0,
        data: [0; 128],
    };
    // Mount ids are never negative: -1 is one the call did not write.
    let mut id: c_int = -1;
    loop {
        // The system call itself, as for statx: the musl that release
        // builds link statically may have no wrapper.
        // SAFETY: `dir` is open for the borrow, `name` is NUL-terminated,
        // `handle` is writable for a `struct file_handle` with the `bytes`
        // of handle it declares, and `id` for one int; the arguments are
        // the system call's, in its order.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_name_to_handle_at,
                dir.as_raw_fd(),
                name.as_ptr(),
                &raw mut handle,
                &raw mut id,
                flags,
            )
        };
        if rc != 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => continue,
                // No handle for this inode, or a longer one than the
                // buffer: the mount id is written all the same.
                Some(libc::EOVERFLOW) => {}
                _ => return Err(error),
            }
        }
        return u64::try_from(id).map_err(|_| io::Error::other("no mount id"));
    }
}

/// The mount point nearest `dir` at it or under it in the mount table, read
/// now; an error where the table cannot be read.
#[cfg(target_os = "linux")]
fn mount_point_under(dir: &Path) -> io::Result<Option<PathBuf>> {
    #[cfg(test)]
    if hook::kernel().no_mount_table {
        return Err(io::Error::from_raw_os_error(libc::ENOENT));
    }
    crate::platform::linux::mount_point_under(dir)
}

/// A test's hook into a removal or a move to the Trash, called with each
/// path just before it is opened, unlinked or renamed, and just after a move
/// to the Trash, so a test can change the tree at that moment: the race they
/// guard against, made to happen every time.
#[cfg(test)]
pub(crate) mod hook {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    type Step = Box<dyn FnMut(&Path)>;

    thread_local! {
        static STEP: RefCell<Option<Step>> = const { RefCell::new(None) };
    }

    /// Calls `step` on this thread at each step of a removal until the
    /// returned guard drops.
    pub(crate) fn on_step(step: impl FnMut(&Path) + 'static) -> Guard {
        STEP.with(|s| *s.borrow_mut() = Some(Box::new(step)));
        Guard
    }

    /// Takes the hook away when dropped.
    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            STEP.with(|s| *s.borrow_mut() = None);
        }
    }

    pub(crate) fn step(path: &Path) {
        step_with(&|| path.to_owned());
    }

    /// [`step`] with the path `path` builds, built only where a hook is
    /// set: a removal builds an entry's path from the names it went down
    /// through.
    pub(crate) fn step_with(path: &dyn Fn() -> PathBuf) {
        STEP.with(|s| {
            if let Some(step) = s.borrow_mut().as_mut() {
                step(&path());
            }
        });
    }

    type Moved = Box<dyn FnMut()>;

    thread_local! {
        static MOVED: RefCell<Option<Moved>> = const { RefCell::new(None) };
    }

    #[cfg(target_os = "linux")]
    thread_local! {
        static NO_NOREPLACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static UNREAD: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
    }

    /// Calls `moved` on this thread just after a move into the Trash has
    /// moved an entry, before what moved is checked, until the returned
    /// guard drops.
    pub(crate) fn on_moved(moved: impl FnMut() + 'static) -> MovedGuard {
        MOVED.with(|m| *m.borrow_mut() = Some(Box::new(moved)));
        MovedGuard
    }

    /// Takes the hook away when dropped.
    pub(crate) struct MovedGuard;

    impl Drop for MovedGuard {
        fn drop(&mut self) {
            MOVED.with(|m| *m.borrow_mut() = None);
        }
    }

    pub(crate) fn moved() {
        MOVED.with(|m| {
            if let Some(moved) = m.borrow_mut().as_mut() {
                moved();
            }
        });
    }

    /// Makes `renameat2` refuse `RENAME_NOREPLACE` with `EINVAL` on this
    /// thread, as NFS, or FUSE without `RENAME2`, does, until the returned
    /// guard drops.
    #[cfg(target_os = "linux")]
    pub(crate) fn without_noreplace() -> NoreplaceGuard {
        NO_NOREPLACE.with(|n| n.set(true));
        NoreplaceGuard
    }

    /// Gives `renameat2` its flag back when dropped.
    #[cfg(target_os = "linux")]
    pub(crate) struct NoreplaceGuard;

    #[cfg(target_os = "linux")]
    impl Drop for NoreplaceGuard {
        fn drop(&mut self) {
            NO_NOREPLACE.with(|n| n.set(false));
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn no_noreplace() -> bool {
        NO_NOREPLACE.with(std::cell::Cell::get)
    }

    /// Makes the read of what a rename into the Trash moved fail with
    /// `errno` on this thread, as a stale NFS handle (`ESTALE`) or a disk
    /// error (`EIO`) makes it, until the returned guard drops.
    #[cfg(target_os = "linux")]
    pub(crate) fn unreadable_after_move(errno: i32) -> UnreadGuard {
        UNREAD.with(|u| u.set(Some(errno)));
        UnreadGuard
    }

    /// Lets the read succeed again when dropped.
    #[cfg(target_os = "linux")]
    pub(crate) struct UnreadGuard;

    #[cfg(target_os = "linux")]
    impl Drop for UnreadGuard {
        fn drop(&mut self) {
            UNREAD.with(|u| u.set(None));
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn unread_after_move() -> Option<i32> {
        UNREAD.with(std::cell::Cell::get)
    }

    /// What the kernel answers a removal, as a test makes it: an older or
    /// more confined kernel than the one the tests run on (Linux).
    #[cfg(target_os = "linux")]
    #[derive(Debug, Clone, Copy, Default)]
    #[allow(clippy::struct_excessive_bools)] // four answers, each on or off
    pub(crate) struct Kernel {
        /// `statx` reports no mount-root attribute in its mask, as before
        /// Linux 5.8.
        pub(crate) no_mount_root: bool,
        /// `statx` fails with `ENOSYS`, as in a sandbox that refuses it.
        pub(crate) no_statx: bool,
        /// `name_to_handle_at` fails with `EOPNOTSUPP`, as on a filesystem
        /// without file handles or in a sandbox that refuses the call.
        pub(crate) no_handles: bool,
        /// `/proc/self/mountinfo` cannot be read, as without `/proc`.
        pub(crate) no_mount_table: bool,
    }

    #[cfg(target_os = "linux")]
    thread_local! {
        static KERNEL: std::cell::Cell<Kernel> = const {
            std::cell::Cell::new(Kernel {
                no_mount_root: false,
                no_statx: false,
                no_handles: false,
                no_mount_table: false,
            })
        };
    }

    /// Makes the kernel answer as `kernel` says on this thread until the
    /// returned guard drops.
    #[cfg(target_os = "linux")]
    pub(crate) fn as_kernel(kernel: Kernel) -> KernelGuard {
        KERNEL.with(|k| k.set(kernel));
        KernelGuard
    }

    /// Gives the kernel back its own answers when dropped.
    #[cfg(target_os = "linux")]
    pub(crate) struct KernelGuard;

    #[cfg(target_os = "linux")]
    impl Drop for KernelGuard {
        fn drop(&mut self) {
            KERNEL.with(|k| k.set(Kernel::default()));
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn kernel() -> Kernel {
        KERNEL.with(std::cell::Cell::get)
    }
}

#[cfg(test)]
mod tests;

mod lookup;
