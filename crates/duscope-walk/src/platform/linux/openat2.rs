//! `openat2(2)` with `RESOLVE_NO_SYMLINKS` (Linux 5.6): an open that follows
//! no symbolic link in any component of its path, `/proc`'s magic links
//! included, and fails with `ELOOP` at the first one. The walk opens the
//! names below a directory it holds this way
//! ([`posix::open_no_links`](super::super::posix)), and `explain --clones`
//! the path it maps ([`super::fiemap`]).
//!
//! The floor is Linux 5.4, which has no such call (`ENOSYS`), and a seccomp
//! filter may refuse it (`EPERM`, as some container runtimes' default
//! profiles do). After the first such answer the process stops asking, and
//! each caller opens its path one component at a time instead.

use std::ffi::CStr;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::platform::posix;

/// `struct open_how` (`linux/openat2.h`), which libc marks non-exhaustive.
#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

/// Set once `openat2` has failed with `ENOSYS` or `EPERM`: the process
/// opens one component at a time from then on.
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// `openat2(2)` of `path` with `flags` and `RESOLVE_NO_SYMLINKS`, relative
/// to the directory open on `dir` or else to the working directory: the
/// descriptor, or the error the kernel gave (`ELOOP` for a link on the
/// way); `None` where the kernel does not offer the call, now or earlier in
/// the process (`ENOSYS`, `EPERM`). Retried on `EINTR`, and parked on
/// `EMFILE` as every open of the walk is ([`posix::parked`]).
pub(in crate::platform) fn no_links(
    dir: Option<BorrowedFd<'_>>,
    path: &CStr,
    flags: libc::c_int,
) -> Option<io::Result<OwnedFd>> {
    if UNAVAILABLE.load(Ordering::Relaxed) {
        return None;
    }
    let how = OpenHow {
        // The flags are positive: the cast keeps their bits.
        #[allow(clippy::cast_sign_loss)]
        flags: flags as u64,
        mode: 0,
        resolve: libc::RESOLVE_NO_SYMLINKS,
    };
    let dir = dir.map_or(libc::AT_FDCWD, |dir| dir.as_raw_fd());
    let opened = if refused() {
        Err(io::Error::from_raw_os_error(libc::EPERM))
    } else {
        posix::parked(|| {
            // The system call itself: neither glibc before 2.42 nor musl wraps
            // it.
            // SAFETY: `dir` is open for the borrow or is AT_FDCWD, `path` is a
            // NUL-terminated C string that outlives the call, and `how` is a
            // `struct open_how` whose size is passed with it, read by the
            // kernel during the call only; the arguments are the system call's,
            // in order.
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_openat2,
                    dir,
                    path.as_ptr(),
                    &raw const how,
                    std::mem::size_of::<OpenHow>(),
                )
            };
            libc::c_int::try_from(rc).unwrap_or(-1)
        })
    };
    match opened {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EPERM)) => {
            UNAVAILABLE.store(true, Ordering::Relaxed);
            None
        }
        opened => Some(opened),
    }
}

/// Test builds: whether the call is to answer `EPERM`, as a seccomp filter
/// that refuses it does ([`posix::NO_LINK_OPEN_REFUSED`]).
#[cfg(test)]
fn refused() -> bool {
    posix::NO_LINK_OPEN_REFUSED.load(Ordering::Relaxed)
}

#[cfg(not(test))]
const fn refused() -> bool {
    false
}

/// Whether the process has stopped asking for `openat2`.
pub(in crate::platform) fn unavailable() -> bool {
    UNAVAILABLE.load(Ordering::Relaxed)
}
