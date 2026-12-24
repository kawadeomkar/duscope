//! `O_NOFOLLOW_ANY`: an open that follows no symbolic link in any component
//! of its path, so a directory on the way swapped for a link fails the open
//! (`ELOOP`) whatever the link's target is. macOS 11 and later, and not in
//! `libc` 0.2.191. The walk opens with it a directory whose parent's
//! descriptor it does not keep, by the names below the nearest directory it
//! holds, and the start of a path it opens by path. And `/.nofollow`, the
//! same for a call that takes only a path.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt as _;
use std::sync::OnceLock;

/// `O_NOFOLLOW_ANY` of `sys/fcntl.h` (macOS 11).
pub(in crate::platform) const O_NOFOLLOW_ANY: libc::c_int = 0x2000_0000;

/// `O_NOFOLLOW_ANY` where this kernel honours it, and `None` where it does
/// not: an older system ignores an unknown open flag. The walk then opens
/// each name of such a path on its own, with `O_NOFOLLOW`, relative to the
/// directory before it. Asked once per process, of `/tmp`, a symbolic link
/// on every macOS.
pub(in crate::platform) fn nofollow_any() -> Option<libc::c_int> {
    static HONOURED: OnceLock<bool> = OnceLock::new();
    let honoured = *HONOURED.get_or_init(|| {
        let honoured = refuses_link(c"/tmp");
        if !honoured {
            log::warn!(
                "this system does not refuse a symbolic link in a path opened with \
                 O_NOFOLLOW_ANY (macOS 11 or later): the scan opens each directory \
                 below another one name at a time"
            );
        }
        honoured
    });
    honoured.then_some(O_NOFOLLOW_ANY)
}

/// `/.nofollow`, before an absolute path, has the lookup of the rest follow
/// no symbolic link in any component, as `O_NOFOLLOW_ANY` has an open, for a
/// call that takes a path and no flag (macOS 15.2: the SDK's `sys/paths.h`
/// spells no prefix, only `RESOLVE_NOFOLLOW_ANY`, a path resolution modifier
/// "added either as prefixes to a path or as arguments to system calls";
/// the prefix is the system's, and this checks it); empty on an older
/// system, where no such path exists. Asked once per process, of `/`.
pub(in crate::platform) fn nofollow_prefix() -> &'static str {
    const PREFIX: &str = "/.nofollow";
    static KNOWN: OnceLock<bool> = OnceLock::new();
    let known = *KNOWN.get_or_init(|| {
        let ident = |path| std::fs::symlink_metadata(path).map(|meta| (meta.dev(), meta.ino()));
        matches!((ident("/.nofollow/"), ident("/")), (Ok(there), Ok(root)) if there == root)
    });
    if known { PREFIX } else { "" }
}

/// Whether opening `link`, a symbolic link to a directory, with
/// `O_NOFOLLOW_ANY` fails with `ELOOP`, as a kernel that honours the flag
/// fails it.
pub(in crate::platform) fn refuses_link(link: &std::ffi::CStr) -> bool {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | O_NOFOLLOW_ANY;
    // SAFETY: `link` is a NUL-terminated C string that outlives the call;
    // open reads it and returns a new descriptor or -1.
    let fd = unsafe { libc::open(link.as_ptr(), flags) };
    if fd >= 0 {
        // SAFETY: `fd` was just returned by open and is owned by no one
        // else; it is closed when dropped.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
        return false;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::ELOOP)
}
