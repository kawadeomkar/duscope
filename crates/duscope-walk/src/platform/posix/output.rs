//! The binary's open of the `-o` file: made without waiting on a FIFO
//! nobody reads, and written through as an open that waits would be.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::thread;
use std::time::Duration;

/// Opens `path` to be written, neither made nor emptied, without waiting:
/// `O_WRONLY|O_NONBLOCK|O_NOCTTY`. A FIFO nobody reads answers `ENXIO` at
/// once ([`nobody_reads`]), where an open that may wait would wait for a
/// reader; a regular file ignores the flag.
pub(crate) fn open_to_write_no_wait(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
}

/// Whether `e`, the failure of [`open_to_write_no_wait`], is `ENXIO`: a
/// FIFO nobody reads, or another entry no write may open (a socket on
/// Linux, a device with no driver).
pub(crate) fn nobody_reads(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::ENXIO)
}

/// The longest [`room`] waits, in microseconds, before the write is tried
/// again whatever `select` said, so that a wakeup lost costs this delay,
/// never a hang.
const LONGEST_WAIT: libc::suseconds_t = 100_000;

/// The sleep where `select` cannot wait ([`room`]).
const SHORT_SLEEP: Duration = Duration::from_millis(5);

/// Writes `buf` through `file`, opened by [`open_to_write_no_wait`], as an
/// open that waits would: where the write would wait (`EAGAIN`, a FIFO's
/// slow reader), it waits until the descriptor can take a write ([`room`],
/// 100 ms at most) and writes again. It waits with `select`, not `poll`,
/// because on a macOS FIFO `poll` answers as soon as one byte is free while
/// a write that does not fit fails until 512 are, so a loop on `poll` turns
/// at full speed, where `select` waits for the 512 the write needs. Where
/// `select` said there was room and the write still found none, a kind it
/// cannot wait on, it sleeps 5 ms before it asks again.
///
/// No flag of the open is changed, so one shared with another process
/// (macOS opens `/dev/fd/N` as a dup of the descriptor) is left as it was.
/// A write of part of `buf` returns its count, and one that would wait
/// writes nothing, so the caller goes on from the count.
pub(crate) fn write_waiting(mut file: &File, buf: &[u8]) -> io::Result<usize> {
    let mut said_room = false;
    loop {
        attempted();
        match file.write(buf) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            written => return written,
        }
        if said_room {
            in_vain();
            thread::sleep(SHORT_SLEEP);
        }
        said_room = room(file)?;
    }
}

/// Waits until `file` can take a write, [`LONGEST_WAIT`] at most, with
/// `select(2)`, and says whether it can. What `select` cannot wait on:
/// - a descriptor at or above `FD_SETSIZE` (1,024 on Linux and macOS),
///   which has no place in an `fd_set`: a 5 ms sleep instead, and no;
/// - a kind with no wait of its own, which `select` calls writable at once:
///   on Linux a file whose driver has no `poll` (a regular file,
///   `/dev/null`), on macOS a device whose driver has no `select` of its
///   own (`/dev/null`, `/dev/zero`, `/dev/random`). None of these says
///   `EAGAIN`;
/// - on Linux, a terminal with one byte of room and a newline next, which
///   its output processing writes as two bytes: `select` calls it writable
///   and the write says `EAGAIN`. The write is tried again only after a 5 ms
///   sleep ([`write_waiting`]). No test holds that sleep, as nothing on
///   macOS is known to need it.
///
/// An interrupted `select` says no, so the write is tried again; any other
/// failure is the answer.
fn room(file: &File) -> io::Result<bool> {
    let fd = file.as_raw_fd();
    if !usize::try_from(fd).is_ok_and(|fd| fd < libc::FD_SETSIZE) {
        thread::sleep(SHORT_SLEEP);
        return Ok(false);
    }
    // SAFETY: an `fd_set` is an array of integers, valid all zero.
    let mut writable: libc::fd_set = unsafe { std::mem::zeroed() };
    // SAFETY: `writable` is borrowed for the call, and `fd` is at least 0
    // and below `FD_SETSIZE` (checked above), so its bit lies within the
    // set's `FD_SETSIZE` bits.
    unsafe { libc::FD_SET(fd, &raw mut writable) };
    let mut longest = libc::timeval {
        tv_sec: 0,
        tv_usec: LONGEST_WAIT,
    };
    // SAFETY: `writable` holds `fd` alone, below the count `fd + 1`, which
    // is at most `FD_SETSIZE` (checked above), so the kernel reads and
    // writes no bit past the set; `writable` and `longest` are borrowed for
    // the call, and the null sets are none. `fd` is `file`'s, open while
    // `file` is borrowed.
    let answer = unsafe {
        libc::select(
            fd + 1,
            std::ptr::null_mut(),
            &raw mut writable,
            std::ptr::null_mut(),
            &raw mut longest,
        )
    };
    if answer >= 0 {
        return Ok(answer > 0);
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::Interrupted {
        Ok(false)
    } else {
        Err(e)
    }
}

/// Counts one write [`write_waiting`] is about to try, at the top of its
/// loop, so that no way round the loop passes it by ([`tests::ATTEMPTS`]).
#[cfg(test)]
fn attempted() {
    tests::ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
}

#[cfg(not(test))]
fn attempted() {}

/// Counts one write of [`write_waiting`]'s that would have waited though
/// `select` had said there was room for it ([`tests::IN_VAIN`]).
#[cfg(test)]
fn in_vain() {
    tests::IN_VAIN.with(|in_vain| in_vain.set(in_vain.get() + 1));
}

#[cfg(not(test))]
fn in_vain() {}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use duscope_testkit::TestEnv;

    use super::super::{nofile, raise_nofile_limit};
    use super::{nobody_reads, open_to_write_no_wait, write_waiting};

    thread_local! {
        /// This thread's count of the writes [`write_waiting`] tried
        /// ([`super::attempted`]).
        pub(super) static ATTEMPTS: Cell<usize> = const { Cell::new(0) };

        /// This thread's count of [`write_waiting`]'s writes that would
        /// have waited though `select` had said there was room for them
        /// ([`super::in_vain`]).
        pub(super) static IN_VAIN: Cell<usize> = const { Cell::new(0) };
    }

    /// Writes `buf` whole to `file` through [`write_waiting`], and answers
    /// what it counted: the writes it tried, and those that would have
    /// waited though `select` had said there was room for them.
    fn counting(file: &File, mut buf: &[u8]) -> (usize, usize) {
        ATTEMPTS.set(0);
        IN_VAIN.set(0);
        while !buf.is_empty() {
            buf = &buf[write_waiting(file, buf).unwrap()..];
        }
        (ATTEMPTS.get(), IN_VAIN.get())
    }

    /// A FIFO in `env`'s temporary folder, and a reader there, opened
    /// without waiting: an open for reading and writing makes the writer
    /// that lets the open for reading go, then closes. The reader's reads
    /// wait.
    fn fifo_read(env: &TestEnv) -> (PathBuf, File) {
        let fifo = env.tmp_dir().join("fifo");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        let both = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();
        let reader = File::open(&fifo).unwrap();
        drop(both);
        (fifo, reader)
    }

    /// What [`counting`] counts of a write of 8 KiB to `file`, the writing
    /// end of `reader`'s FIFO, left with 100 bytes of room, fewer than the 512
    /// a write that does not fit needs on macOS, while `reader` takes nothing
    /// for a second.
    fn stalled(file: File, mut reader: File) -> (usize, usize) {
        // Full to the byte: writes of 64 KiB, then of each power of two
        // down to one byte, until each would wait.
        for size in (0..=16).rev().map(|power| 1 << power) {
            while (&file).write(&vec![0; size]).is_ok() {}
        }
        let mut taken = [0; 100];
        reader.read_exact(&mut taken).unwrap();
        let writer = thread::spawn(move || counting(&file, &[1; 8192]));
        thread::sleep(Duration::from_secs(1));
        // Now read, so the writer goes on and ends; it closes the FIFO.
        let mut read = Vec::new();
        reader.read_to_end(&mut read).unwrap();
        writer.join().unwrap()
    }

    /// A FIFO with a little room, and a reader that takes nothing for a
    /// second: the writer waits, it does not turn. Counted, not timed: a loop
    /// that turns tries hundreds of thousands of writes in that second, one
    /// that waits about ten (100 ms each), and `select` never says there is
    /// room the write does not find. Linux: a full FIFO with room in no page,
    /// so the same by its own reading.
    #[test]
    fn p5_sec_09_a_fifo_with_little_room_is_waited_on_not_turned_on() {
        let env = TestEnv::new();
        let (fifo, reader) = fifo_read(&env);
        let (attempts, in_vain) = stalled(open_to_write_no_wait(&fifo).unwrap(), reader);
        assert!(attempts < 1000, "{attempts} writes tried in about a second");
        assert_eq!(in_vain, 0, "select said there was room {in_vain} times");
    }

    /// The same through a descriptor an `fd_set` has no place for, which
    /// `select` cannot wait on: 5 ms sleeps, about 200 in the second at most.
    /// Given to `FD_SET`, it would abort the process.
    #[test]
    fn p5_sec_09_a_descriptor_past_the_end_of_an_fd_set_is_slept_on() {
        const PAST: u16 = 1100;
        let past = libc::c_int::from(PAST);
        raise_nofile_limit();
        let most = nofile().unwrap().rlim_cur;
        if most <= libc::rlim_t::from(PAST) {
            eprintln!("skipped: the limit of {most} open files leaves no descriptor {PAST}");
            return;
        }
        let env = TestEnv::new();
        let (fifo, reader) = fifo_read(&env);
        let low = open_to_write_no_wait(&fifo).unwrap();
        // SAFETY: `low` is open; F_DUPFD_CLOEXEC returns a new descriptor at
        // or above `past`, or -1, and closes none.
        let high = unsafe { libc::fcntl(low.as_raw_fd(), libc::F_DUPFD_CLOEXEC, past) };
        assert!(high >= past, "{}", std::io::Error::last_os_error());
        // SAFETY: `high` was just returned by fcntl and is owned by nothing
        // else.
        let file = unsafe { File::from_raw_fd(high) };
        drop(low);
        let (attempts, _) = stalled(file, reader);
        assert!(attempts < 1000, "{attempts} writes tried in about a second");
    }

    /// A reader that takes one byte per read, as a shell's `read` does, of
    /// 64 KiB: the writer wakes about once per 512 bytes of room, as a write
    /// that waits in the kernel would, not once per byte. Counted, not
    /// timed: below 1,000 writes tried, and `select` never says there is
    /// room the write does not find.
    #[test]
    fn p5_sec_09_a_reader_of_one_byte_at_a_time_wakes_the_writer_seldom() {
        let env = TestEnv::new();
        let (fifo, mut reader) = fifo_read(&env);
        let file = open_to_write_no_wait(&fifo).unwrap();
        let output: Vec<u8> = (0..65_536_u32).map(|n| n.to_le_bytes()[0]).collect();
        let bytewise = thread::spawn(move || {
            let (mut read, mut one) = (Vec::new(), [0; 1]);
            while reader.read(&mut one).unwrap() == 1 {
                read.push(one[0]);
            }
            read
        });
        let (attempts, in_vain) = counting(&file, &output);
        drop(file);
        assert!(bytewise.join().unwrap() == output);
        assert!(
            attempts < 1000,
            "{attempts} writes tried for 64 KiB read a byte at a time"
        );
        assert_eq!(in_vain, 0, "select said there was room {in_vain} times");
    }

    /// Whether the open of `fd` has `O_NONBLOCK`.
    fn waits_not(fd: &impl AsRawFd) -> bool {
        // SAFETY: the descriptor is open while it is borrowed; F_GETFL only
        // reads the open's flags.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0, "{}", std::io::Error::last_os_error());
        flags & libc::O_NONBLOCK != 0
    }

    #[test]
    fn p5_sec_09_a_fifo_nobody_reads_answers_at_once() {
        let env = TestEnv::new();
        let fifo = env.tmp_dir().join("fifo");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        // Nobody reads: ENXIO, on a thread, so an open that waits fails the
        // test instead of holding it.
        let (sent, answer) = mpsc::channel();
        let path = fifo.clone();
        let opener = thread::spawn(move || sent.send(open_to_write_no_wait(&path).map(drop)));
        let Ok(answered) = answer.recv_timeout(Duration::from_secs(10)) else {
            // A reader (this open reads and writes, and never waits) lets
            // the waiting open go.
            drop(OpenOptions::new().read(true).write(true).open(&fifo));
            opener.join().unwrap().unwrap();
            panic!("the open of a FIFO nobody reads waited for a reader");
        };
        let e = answered.unwrap_err();
        assert!(nobody_reads(&e), "{e}");
        // A reader there: opened at once, and it does not wait.
        let _reader = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        assert!(waits_not(&open_to_write_no_wait(&fifo).unwrap()));
    }

    #[test]
    fn p5_sec_09_a_shared_open_keeps_its_flags_and_every_byte_arrives() {
        // A pipe whose write end does not wait, as a parent may hand one,
        // opened again by its /dev/fd name: on macOS that open is the same
        // open as the parent's.
        let (mut reader, end) = std::io::pipe().unwrap();
        // SAFETY: `end` is open while it is borrowed; F_SETFL takes the
        // flags as an int and changes only the open's status flags.
        let set = unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
        let named = format!("/dev/fd/{}", end.as_raw_fd());
        let file = open_to_write_no_wait(Path::new(&named)).unwrap();
        let output: Vec<u8> = (0..1_048_576_u32).map(|n| n.to_le_bytes()[0]).collect();
        let slow = thread::spawn(move || {
            let (mut read, mut chunk) = (Vec::new(), [0; 16_384]);
            while let n @ 1.. = reader.read(&mut chunk).unwrap() {
                read.extend_from_slice(&chunk[..n]);
                thread::sleep(Duration::from_millis(2));
            }
            read
        });
        // Far more than a pipe holds: each write that would wait waits.
        let mut rest = &output[..];
        while !rest.is_empty() {
            rest = &rest[write_waiting(&file, rest).unwrap()..];
        }
        assert!(waits_not(&end), "the parent's open lost O_NONBLOCK");
        drop((file, end));
        assert!(slow.join().unwrap() == output);
    }
}
