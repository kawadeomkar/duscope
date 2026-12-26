//! A file given its name in a directory without replacing what has that
//! name, a file synced to the disk, and a directory made the owner's
//! alone: how a saved scan is put in place.

use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::unlink::CheckedDir;

/// Gives what is at `path` the mode 0700, the owner's alone, never through
/// a symbolic link at its last component: `fchmodat(2)` with
/// `AT_SYMLINK_NOFOLLOW`. Unlike a mode set through a descriptor, which
/// needs the directory opened to read, this needs no permission on the
/// directory itself, so one made under a umask that clears its owner's read
/// bit is given its mode too.
///
/// # Errors
///
/// [`io::ErrorKind::Unsupported`] where the C library cannot set a mode
/// without following a link (glibc before 2.32; glibc without `/proc`), or
/// where a symbolic link is at `path` on Linux, nothing changed; musl
/// without `/proc` says [`io::ErrorKind::NotFound`]; otherwise the system's
/// error.
pub(crate) fn make_private(path: &Path) -> io::Result<()> {
    let name = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    super::retry(|| {
        // SAFETY: `name` is NUL-terminated and outlives the call; `AT_FDCWD`
        // resolves a relative path as every path call of the process does.
        unsafe {
            libc::fchmodat(
                libc::AT_FDCWD,
                name.as_ptr(),
                libc::S_IRWXU,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        }
    })
    .map_err(|e| match e.raw_os_error() {
        Some(n) if n == libc::EINVAL || n == libc::ENOSYS || not_supported(n) => io::Error::new(
            io::ErrorKind::Unsupported,
            format!("cannot set a mode without following a link ({e})"),
        ),
        _ => e,
    })
}

/// Renames `from` to `to`, both names in `dir`, only where nothing is at
/// `to`: the system's rename that refuses a name taken, `renameat2(2)`'s
/// `RENAME_NOREPLACE` on Linux and `renameatx_np(2)`'s `RENAME_EXCL` on
/// macOS, through `dir`'s descriptor. Nothing at `to` is ever replaced.
///
/// # Errors
///
/// [`io::ErrorKind::AlreadyExists`] when something is at `to`;
/// [`io::ErrorKind::Unsupported`] where the filesystem or the kernel has no
/// such rename (Linux: `EINVAL` from NFS, 9p, some FUSE and overlay setups,
/// `ENOSYS` before 3.15; macOS: `ENOTSUP`), when nothing was renamed;
/// [`io::ErrorKind::InvalidInput`] when a name is not one name in the
/// directory; otherwise the rename's error.
pub(crate) fn rename_no_replace(dir: &CheckedDir, from: &OsStr, to: &OsStr) -> io::Result<()> {
    one_name_each(from, to)?;
    super::with_c_name(from.as_bytes(), |old| {
        super::with_c_name(to.as_bytes(), |new| {
            exclusive_rename(dir.fd(), old, new).map_err(|e| {
                if refused_flag(&e) {
                    io::Error::new(
                        io::ErrorKind::Unsupported,
                        format!("the filesystem cannot rename without replacing ({e})"),
                    )
                } else {
                    e
                }
            })
        })
    })
}

/// Gives the file `from` in `dir` the name `to` there too, only where
/// nothing is at `to`: `linkat(2)` through `dir`'s descriptor, which never
/// replaces and never follows a symbolic link at `from`. The fallback of
/// [`rename_no_replace`] where the filesystem has no such rename: the
/// caller removes `from` after.
///
/// # Errors
///
/// [`io::ErrorKind::AlreadyExists`] when something is at `to`;
/// [`io::ErrorKind::InvalidInput`] when a name is not one name in the
/// directory; otherwise the link's error (`EPERM` or `ENOTSUP` where the
/// filesystem has no hard links, as FAT and exFAT have none).
pub(crate) fn link_no_replace(dir: &CheckedDir, from: &OsStr, to: &OsStr) -> io::Result<()> {
    one_name_each(from, to)?;
    super::with_c_name(from.as_bytes(), |old| {
        super::with_c_name(to.as_bytes(), |new| {
            let fd = dir.fd().as_raw_fd();
            super::retry(|| {
                // SAFETY: `fd` is the directory's, open for the borrow of
                // `dir`, and both names are NUL-terminated; flags 0 never
                // follows a link at `old`.
                unsafe { libc::linkat(fd, old.as_ptr(), fd, new.as_ptr(), 0) }
            })
        })
    })
}

/// Syncs `file`'s data and status to the disk. On macOS, to the disk's own
/// medium past its cache (`F_FULLFSYNC`, which `std`'s `sync_all` asks for
/// and fails where it fails); where the filesystem has no such sync (an SMB
/// share, a FUSE filesystem, some external drives: `ENOTSUP`, `ENOTTY` or
/// `EINVAL`), `fsync(2)` instead, as `SQLite`'s own unix VFS falls back. On
/// Linux, `fsync(2)`.
///
/// # Errors
///
/// The sync's error.
pub(crate) fn sync_file(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let fd = file.as_raw_fd();
        let full = || {
            super::retry(|| {
                // SAFETY: `fd` is `file`'s, open for its borrow;
                // F_FULLFSYNC takes no argument.
                let rc = unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) };
                if rc == -1 { -1 } else { 0 }
            })
        };
        let plain = || {
            super::retry(|| {
                // SAFETY: `fd` is `file`'s, open for its borrow.
                unsafe { libc::fsync(fd) }
            })
        };
        fully_or_plainly(full, plain)
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

/// `full`'s sync, and where it fails because the filesystem has none, the
/// plain one, `plain`.
#[cfg(any(target_os = "macos", test))]
fn fully_or_plainly(
    full: impl FnOnce() -> io::Result<()>,
    plain: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match full() {
        Err(e)
            if e.raw_os_error()
                .is_some_and(|n| n == libc::ENOTTY || n == libc::EINVAL || not_supported(n)) =>
        {
            plain()
        }
        synced => synced,
    }
}

/// Whether `error`, from [`exclusive_rename`], says the filesystem or the
/// kernel refused its flag, having renamed nothing.
fn refused_flag(error: &io::Error) -> bool {
    error
        .raw_os_error()
        .is_some_and(|n| n == libc::EINVAL || n == libc::ENOSYS || not_supported(n))
}

/// Whether the error number `n` says the operation is not supported:
/// `ENOTSUP` or `EOPNOTSUPP`, two numbers on macOS and one on Linux, so a
/// comparison each, where one pattern for both would be unreachable there.
fn not_supported(n: i32) -> bool {
    n == libc::ENOTSUP || n == libc::EOPNOTSUPP
}

/// `from` and `to`, each one name in a directory, or why not.
fn one_name_each(from: &OsStr, to: &OsStr) -> io::Result<()> {
    let one = |name: &OsStr| {
        let name = name.as_bytes();
        !name.is_empty() && name != b"." && name != b".." && !name.contains(&b'/')
    };
    if one(from) && one(to) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not one name in the directory",
        ))
    }
}

/// `renameat2(2)` of `old` to `new`, both in the directory open on `dir`,
/// with `RENAME_NOREPLACE`.
#[cfg(target_os = "linux")]
fn exclusive_rename(dir: BorrowedFd<'_>, old: &CStr, new: &CStr) -> io::Result<()> {
    let fd = dir.as_raw_fd();
    super::retry(|| {
        // The system call itself, as `unlink.rs` makes it: the musl that
        // release builds link statically may have no wrapper.
        // SAFETY: `fd` is open for the borrow of `dir` and both names are
        // NUL-terminated; the arguments are the system call's, in its order.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                fd,
                old.as_ptr(),
                fd,
                new.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc == 0 { 0 } else { -1 }
    })
}

/// `renameatx_np(2)` of `old` to `new`, both in the directory open on
/// `dir`, with `RENAME_EXCL`.
#[cfg(target_os = "macos")]
fn exclusive_rename(dir: BorrowedFd<'_>, old: &CStr, new: &CStr) -> io::Result<()> {
    let fd = dir.as_raw_fd();
    super::retry(|| {
        // SAFETY: `fd` is open for the borrow of `dir` and both names are
        // NUL-terminated.
        unsafe { libc::renameatx_np(fd, old.as_ptr(), fd, new.as_ptr(), libc::RENAME_EXCL) }
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::io;

    use duscope_testkit::TestEnv;

    use super::{fully_or_plainly, link_no_replace, make_private, rename_no_replace, sync_file};
    use crate::CheckedDir;

    /// A directory of the test's own, opened as a save opens `scans`.
    fn folder(env: &TestEnv, name: &str) -> (std::path::PathBuf, CheckedDir) {
        let dir = fs::canonicalize(env.tmp_dir()).unwrap().join(name);
        fs::create_dir_all(&dir).unwrap();
        let opened = CheckedDir::open(&dir).unwrap();
        (dir, opened)
    }

    /// P5-CORE-30: the rename a save puts its file in place with renames
    /// where nothing is at the name, and where a file is, refuses with
    /// `AlreadyExists` and leaves both files as they were.
    #[test]
    fn p5_core_30_the_rename_never_replaces_a_file() {
        let env = TestEnv::new();
        let (dir, opened) = folder(&env, "rename");
        fs::write(dir.join("new"), b"new").unwrap();
        rename_no_replace(&opened, OsStr::new("new"), OsStr::new("placed")).unwrap();
        assert_eq!(fs::read(dir.join("placed")).unwrap(), b"new");
        assert!(!dir.join("new").exists());
        fs::write(dir.join("second"), b"second").unwrap();
        let refused =
            rename_no_replace(&opened, OsStr::new("second"), OsStr::new("placed")).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists, "{refused}");
        assert_eq!(fs::read(dir.join("placed")).unwrap(), b"new");
        assert_eq!(fs::read(dir.join("second")).unwrap(), b"second");
        // A symbolic link, even to nothing, holds the name as a file does.
        std::os::unix::fs::symlink("nowhere", dir.join("link")).unwrap();
        let refused =
            rename_no_replace(&opened, OsStr::new("second"), OsStr::new("link")).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists, "{refused}");
        assert!(fs::symlink_metadata(dir.join("link")).unwrap().is_symlink());
        for name in ["", ".", "..", "a/b"] {
            let refused =
                rename_no_replace(&opened, OsStr::new("second"), OsStr::new(name)).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
    }

    /// P5-CORE-30: the fallback's link gives the file its second name
    /// where nothing is at it, and where a file is, refuses with
    /// `AlreadyExists`, the file there unchanged.
    #[test]
    fn p5_core_30_the_link_never_replaces_a_file() {
        use std::os::unix::fs::MetadataExt;

        let env = TestEnv::new();
        let (dir, opened) = folder(&env, "link");
        fs::write(dir.join("new"), b"new").unwrap();
        link_no_replace(&opened, OsStr::new("new"), OsStr::new("placed")).unwrap();
        let (a, b) = (
            fs::metadata(dir.join("new")).unwrap(),
            fs::metadata(dir.join("placed")).unwrap(),
        );
        assert_eq!((a.dev(), a.ino()), (b.dev(), b.ino()));
        assert_eq!(a.nlink(), 2);
        fs::write(dir.join("taken"), b"taken").unwrap();
        let refused = link_no_replace(&opened, OsStr::new("new"), OsStr::new("taken")).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists, "{refused}");
        assert_eq!(fs::read(dir.join("taken")).unwrap(), b"taken");
    }

    /// P5-CORE-30: a sync whose full form the filesystem does not have
    /// (`ENOTSUP`, `ENOTTY`, `EINVAL`, as macOS's `F_FULLFSYNC` gives on an
    /// SMB share) falls back to the plain one; any other failure is the
    /// sync's, with no fallback. And a sync of a real file succeeds.
    #[test]
    fn p5_core_30_a_sync_the_filesystem_cannot_do_fully_is_done_plainly() {
        for errno in [libc::ENOTSUP, libc::ENOTTY, libc::EINVAL] {
            let plain = std::cell::Cell::new(false);
            fully_or_plainly(
                || Err(io::Error::from_raw_os_error(errno)),
                || {
                    plain.set(true);
                    Ok(())
                },
            )
            .unwrap();
            assert!(plain.get(), "errno {errno}");
        }
        let plain = std::cell::Cell::new(false);
        let failed = fully_or_plainly(
            || Err(io::Error::from_raw_os_error(libc::EIO)),
            || {
                plain.set(true);
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(failed.raw_os_error(), Some(libc::EIO));
        assert!(!plain.get());
        let env = TestEnv::new();
        let file = env.tmp_dir().join("synced");
        fs::write(&file, b"x").unwrap();
        sync_file(&fs::File::open(&file).unwrap()).unwrap();
    }

    /// P5-CORE-30: a directory with no permission for its owner at all, as
    /// a umask of 0777 makes one, is given 0700 by its name, which needs no
    /// permission on it; a symbolic link at the name is never followed, so
    /// the directory it leads to keeps its mode.
    #[test]
    fn p5_core_30_a_directory_its_owner_cannot_read_is_made_private() {
        use std::os::unix::fs::PermissionsExt;

        let env = TestEnv::new();
        let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        let dir = env.tmp_dir().join("closed");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        make_private(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        let target = env.tmp_dir().join("open");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        let link = env.tmp_dir().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // Linux refuses a link at the name (Unsupported); macOS sets the
        // link's own mode. Neither touches the directory behind it.
        let _ = make_private(&link);
        assert_eq!(mode(&target), 0o755);
    }
}
