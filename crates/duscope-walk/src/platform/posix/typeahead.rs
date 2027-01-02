//! What was typed at a terminal around a question: discarded before it, and
//! looked for behind its answer, so that the answer read is one typed to it.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::time::{Duration, Instant};

/// Discards what the terminal open on `fd` has received and no process has
/// read, a line not ended yet among it (`tcflush` with `TCIFLUSH`).
pub(crate) fn discard_terminal_input(fd: BorrowedFd<'_>) -> io::Result<()> {
    loop {
        // SAFETY: the descriptor is open for the borrow, and tcflush takes no
        // memory of ours.
        if unsafe { libc::tcflush(fd.as_raw_fd(), libc::TCIFLUSH) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Whether the terminal open on `fd` has a line to read, or gets one within
/// `wait`. Asked of `select`, not `poll`, which on macOS cannot wait on
/// `/dev/tty`. A terminal that gives lines says nothing of one not ended,
/// on either system.
///
/// # Errors
///
/// `Unsupported` for a descriptor at or above `FD_SETSIZE`, which has no
/// place in an `fd_set`; otherwise `select`'s.
pub(crate) fn terminal_line_within(fd: BorrowedFd<'_>, wait: Duration) -> io::Result<bool> {
    let fd = fd.as_raw_fd();
    if !usize::try_from(fd).is_ok_and(|fd| fd < libc::FD_SETSIZE) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let until = Instant::now() + wait;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let mut timeout = libc::timeval {
            tv_sec: libc::time_t::try_from(left.as_secs()).unwrap_or(libc::time_t::MAX),
            // Under 1,000,000, which the type holds on both systems.
            tv_usec: libc::suseconds_t::try_from(left.as_micros() % 1_000_000).unwrap_or(0),
        };
        // SAFETY: an `fd_set` is an array of integers, valid all zero.
        let mut readable: libc::fd_set = unsafe { std::mem::zeroed() };
        // SAFETY: `readable` is borrowed for the call, and `fd` is at least 0
        // and below `FD_SETSIZE` (checked above), so its bit lies within the
        // set's `FD_SETSIZE` bits.
        unsafe { libc::FD_SET(fd, &raw mut readable) };
        // SAFETY: `readable` holds `fd` alone, below the count `fd + 1`,
        // which is at most `FD_SETSIZE` (checked above), so the kernel reads
        // and writes no bit past the set; `readable` and `timeout` are
        // borrowed for the call, and the null sets are none. The descriptor
        // is open for the borrow.
        let answer = unsafe {
            libc::select(
                fd + 1,
                &raw mut readable,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut timeout,
            )
        };
        if answer >= 0 {
            return Ok(answer > 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
