//! A saved scan's file as its reader opens it: once, without waiting, and
//! only a regular file ([`open_regular`]), named to `SQLite` by its
//! descriptor where the platform can ([`descriptor_path`]); how many bytes
//! of it hold data, as the filesystem maps them: `lseek`'s `SEEK_DATA` and
//! `SEEK_HOLE`, which read no contents; and the memory the process has
//! held at its peak ([`peak_resident`]), by which a test measures what
//! reading one costs from outside the code that reads it.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// Opens the regular file at `path` to read, without waiting, and returns
/// it: `O_RDONLY|O_NONBLOCK|O_NOFOLLOW|O_NOCTTY`, as `read_regular` opens.
/// An `lstat` answers first, so a FIFO, a device or a symbolic link at the
/// path is refused without being opened, and a FIFO's writer never sees a
/// reader come and go; the file is then checked again through the
/// descriptor, so nothing swapped in after the `lstat` is returned. The
/// open never waits: a FIFO swapped in between the two opens without a
/// writer (`O_NONBLOCK`) and is refused by the second check. `O_NONBLOCK`
/// changes nothing for a regular file's reads.
pub(crate) fn open_regular(path: &Path) -> io::Result<File> {
    open_checked(path, || ())
}

/// [`open_regular`], `between` run after the `lstat` and before the open:
/// a test's swap of what the path names.
fn open_checked(path: &Path, between: impl FnOnce()) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    let link = || io::Error::new(io::ErrorKind::InvalidInput, "a symbolic link, not followed");
    let check = |meta: &std::fs::Metadata| {
        if meta.is_symlink() {
            Err(link())
        } else if meta.is_file() {
            Ok(())
        } else if meta.is_dir() {
            Err(io::ErrorKind::IsADirectory.into())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ))
        }
    };
    check(&std::fs::symlink_metadata(path)?)?;
    between();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => link(),
            _ => e,
        })?;
    check(&file.metadata()?)?;
    Ok(file)
}

/// How many times [`descriptor_path`] asks `lstat` of `/dev/fd/N` while it
/// fails with `EBADF`. On macOS `fdesc`'s node for a descriptor number is
/// one for every process, and an `lstat` of it fails with `EBADF`, the
/// descriptor open all along, while another process or thread looks up its
/// own `/dev/fd/N` of the same `N`: on an Apple M5 Pro, 0.4% of the
/// lookups of two processes holding descriptor 3, 11% of six, 35% of
/// sixteen, never one of a process alone or of six holding 3 to 8, and
/// never `open(2)`. A failure repeats as a coin does: the longest run in
/// sixteen processes' 320,000 lookups was 12.
#[cfg(target_os = "macos")]
const NAME_TRIES: u32 = 64;

/// A name that opens `file` itself, never what its path names now: on
/// macOS `/dev/fd/N`, `fdesc`'s node for descriptor `N`, which `lstat`
/// reports as the file's own type and inode (under `fdesc`'s own device),
/// not a link, and whose open duplicates the descriptor. `SQLite` resolves
/// only symbolic links in a name it opens, so it reads the open file.
///
/// An error where the platform names descriptors and this one's name
/// fails: its `lstat` fails [`NAME_TRIES`] times running, or reports
/// another file (not a regular file, or another inode). The caller then
/// refuses the file rather than open its path. The length is not
/// compared: a writer of the file moves it between the two stats, and
/// the name is the file's whatever its length.
#[cfg(target_os = "macos")]
pub(crate) fn descriptor_path(file: &File) -> io::Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;

    let name = PathBuf::from(format!("/dev/fd/{}", file.as_raw_fd()));
    let mut tries = 0;
    let named = loop {
        match std::fs::symlink_metadata(&name) {
            Err(e) if e.raw_os_error() == Some(libc::EBADF) && tries + 1 < NAME_TRIES => {
                tries += 1;
                std::thread::yield_now();
            }
            named => break named?,
        }
    };
    let held = file.metadata()?;
    if named.is_file() && named.ino() == held.ino() {
        Ok(Some(name))
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "its descriptor's name reports another file",
        ))
    }
}

/// A name that opens `file` itself: none on Linux, whose `/dev/fd/N`
/// `SQLite` resolves back to the file's path (see the macOS twin), so the
/// caller hands `SQLite` the path.
#[cfg(not(target_os = "macos"))]
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn descriptor_path(_file: &File) -> io::Result<Option<PathBuf>> {
    Ok(None)
}

/// The bytes of `file` that hold data, from its start, counted until they
/// reach `enough` or the file ends: the sum of its data regions, a hole
/// counting none. Where the filesystem maps no holes, Linux's `lseek(2)`
/// reports the whole file as data, as an `NFSv3` client does; macOS's
/// fails with the filesystem's error where it does not answer
/// `FSIOC_FIOSEEKDATA`, and APFS answers `ENXIO` at 0, no data, for a file
/// it has compressed (decmpfs), whose blocks hold its data unmapped.
/// `OpenZFS`, asked of a file whose writes have not synced, waits for them
/// or reports the whole file (`zfs_dmu_offset_next_sync`). Each step
/// moves past one data region, so the count ends; a region that `lseek`
/// places before the last one's end ends it too. The calls move the
/// descriptor's offset, which a read through `file` then starts from.
pub(crate) fn data_bytes(file: &File, enough: u64) -> io::Result<u64> {
    let fd = file.as_raw_fd();
    data_regions(
        |at, whence| {
            // SAFETY: lseek takes a descriptor and an offset, reads and
            // writes no memory of the caller's, and `fd` is `file`'s, open
            // for the whole call; it moves only that descriptor's offset.
            let to = unsafe { libc::lseek(fd, at, whence) };
            if to < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(to)
            }
        },
        enough,
    )
}

/// [`data_bytes`]'s count, `seek` the `lseek` it asks (`SEEK_DATA` or
/// `SEEK_HOLE` from an offset): a test's answers in place of a
/// filesystem's.
fn data_regions(
    mut seek: impl FnMut(libc::off_t, libc::c_int) -> io::Result<libc::off_t>,
    enough: u64,
) -> io::Result<u64> {
    let mut data = 0u64;
    let mut at: libc::off_t = 0;
    while data < enough {
        let start = match seek(at, libc::SEEK_DATA) {
            Ok(start) => start,
            // No data at or past `at`: the rest of the file is a hole.
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => break,
            Err(e) => return Err(e),
        };
        // The next data region is at or past `at`; a call that answers
        // one before it ends the count rather than count a region twice.
        if start < at {
            break;
        }
        let end = seek(start, libc::SEEK_HOLE)?;
        // The hole after a data region is past its start; a call that
        // says otherwise ends the count rather than repeat it.
        if end <= start {
            break;
        }
        data = data.saturating_add(u64::try_from(end - start).unwrap_or(u64::MAX));
        at = end;
    }
    Ok(data)
}

/// The most memory the process has held resident at once, in bytes:
/// `getrusage`'s `ru_maxrss`, which Linux counts in KiB and macOS in bytes.
/// `None` where the call fails.
pub(crate) fn peak_resident() -> Option<u64> {
    // SAFETY: `rusage` is plain data, for which all-zero bytes are a valid
    // value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` lives through the call, which only writes it.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) } != 0 {
        return None;
    }
    let most = u64::try_from(usage.ru_maxrss).ok()?;
    #[cfg(target_os = "linux")]
    let most = most.saturating_mul(1024);
    Some(most)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::{self, Write};
    use std::os::unix::fs::{FileExt, FileTypeExt};

    use super::{
        data_bytes, data_regions, descriptor_path, open_checked, open_regular, peak_resident,
    };

    /// A file written whole is data from end to end; one whose length is
    /// set past what was written holds the written bytes alone where the
    /// filesystem maps holes, and its whole length where it does not. The
    /// count stops once it reaches what was asked.
    #[test]
    fn p5_sec_11_the_data_a_file_holds_is_its_data_regions() {
        let env = duscope_testkit::TestEnv::new();
        let dir = env.tmp_dir();
        let whole = dir.join("whole");
        let mut file = File::create(&whole).unwrap();
        file.write_all(&vec![7u8; 1 << 20]).unwrap();
        file.sync_all().unwrap();
        let file = File::open(&whole).unwrap();
        assert_eq!(data_bytes(&file, u64::MAX).unwrap(), 1 << 20);
        assert!(data_bytes(&file, 4096).unwrap() >= 4096);
        assert_eq!(data_bytes(&file, 0).unwrap(), 0);

        let sparse = dir.join("sparse");
        let file = File::create(&sparse).unwrap();
        file.write_all_at(&vec![7u8; 1 << 16], 0).unwrap();
        file.set_len(1 << 30).unwrap();
        file.sync_all().unwrap();
        let file = File::open(&sparse).unwrap();
        let data = data_bytes(&file, u64::MAX).unwrap();
        // APFS, and every Linux filesystem a test's directory is on, map
        // holes.
        assert!(
            (1 << 16..1 << 24).contains(&data),
            "{data} bytes of data: no hole"
        );
        let empty = dir.join("empty");
        File::create(&empty).unwrap();
        assert_eq!(
            data_bytes(&File::open(&empty).unwrap(), u64::MAX).unwrap(),
            0
        );
        fs::remove_file(&sparse).unwrap();
    }

    /// A FIFO at the path, with a writer blocked opening it, is refused at
    /// once and unopened: the writer never wakes. So are a device, a
    /// symbolic link and a directory; a regular file is opened and read.
    #[test]
    fn p5_sec_11_open_regular_refuses_a_fifo_at_once() {
        use std::io::{ErrorKind, Read};
        use std::os::unix::fs::OpenOptionsExt;
        use std::path::PathBuf;
        use std::sync::mpsc;
        use std::thread;
        use std::time::Duration;

        let env = duscope_testkit::TestEnv::new();
        let dir = env.tmp_dir();
        let fifo = dir.join("fifo");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        let (tx, woke) = mpsc::channel();
        let writer = {
            let fifo = fifo.clone();
            thread::spawn(move || {
                let _open = fs::OpenOptions::new().write(true).open(&fifo);
                let _ = tx.send(());
            })
        };
        thread::sleep(Duration::from_millis(100));
        fs::write(dir.join("file"), b"text").unwrap();
        std::os::unix::fs::symlink("file", dir.join("link")).unwrap();
        // On a thread, under a watchdog: an open that waited would hold
        // the test for ever.
        let (done, answered) = mpsc::channel();
        let paths = [fifo.clone(), PathBuf::from("/dev/null"), dir.join("link")];
        thread::spawn(move || {
            for path in paths {
                let _ = done.send((path.clone(), open_regular(&path).map(|_| ())));
            }
        });
        for _ in 0..3 {
            let (path, opened) = answered
                .recv_timeout(Duration::from_secs(5))
                .expect("open_regular waited");
            let error = opened.unwrap_err();
            assert_eq!(
                error.kind(),
                ErrorKind::InvalidInput,
                "{}: {error}",
                path.display()
            );
        }
        assert!(
            woke.recv_timeout(Duration::from_millis(200)).is_err(),
            "the FIFO was opened"
        );
        assert_eq!(
            open_regular(&dir).unwrap_err().kind(),
            ErrorKind::IsADirectory
        );
        let mut text = String::new();
        open_regular(&dir.join("file"))
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "text");
        // Wakes the writer.
        let _read = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        writer.join().unwrap();
        assert!(woke.recv().is_ok(), "the writer did not wake");
    }

    /// On macOS the descriptor's name opens the file it was opened on, after
    /// a FIFO has taken its path; on Linux there is none.
    #[test]
    fn p5_sec_11_the_descriptor_name_opens_the_checked_file() {
        use std::io::Read;

        let env = duscope_testkit::TestEnv::new();
        let dir = env.tmp_dir();
        let path = dir.join("scan");
        fs::write(&path, b"checked").unwrap();
        let file = open_regular(&path).unwrap();
        let Some(name) = descriptor_path(&file).unwrap() else {
            assert!(
                cfg!(not(target_os = "macos")),
                "no descriptor name on macOS"
            );
            return;
        };
        assert!(name.starts_with("/dev/fd"), "{}", name.display());
        fs::remove_file(&path).unwrap();
        let made = env.command("mkfifo").arg(&path).status().unwrap();
        assert!(made.success());
        let mut text = String::new();
        open_regular(&name)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "checked");
    }

    /// The name is given while other threads look up the same `/dev/fd/N`,
    /// which fails some of their lookups and some of its own with `EBADF`
    /// for a moment on macOS: an honest file is never sent to its path for
    /// that. A race gives the name 5,000 times, every one of them the name.
    /// On a loaded machine the four threads may not be scheduled before the
    /// 5,000 are given (10 to 30 ms in a debug build, with nothing in their
    /// way): then none of their lookups fails, the race did not run, and it
    /// is run again, `RACES` times at most, `AGAIN` apart. If none ever
    /// runs, the test fails.
    #[test]
    fn p5_sec_11_the_descriptor_name_is_given_while_others_look_it_up() {
        use std::os::fd::AsRawFd;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        use std::thread;
        use std::time::Duration;

        // Measured on an 18-core Mac, debug build, in 1,010 runs at load 13
        // to 83 (CPU-bound processes, or the crate's own suite): 4 races did
        // not run, all at load 60 or more, each its run's first, and the
        // second ran. 50 races, 20 ms apart, are 25 times the most a run
        // needed, and outlast 1.4 s of races that do not run.
        const RACES: u32 = 50;
        const AGAIN: Duration = Duration::from_millis(20);

        /// Sets `stop` as a race ends, by a panic too: the four threads end
        /// and their scope returns.
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }

        let env = duscope_testkit::TestEnv::new();
        let path = env.tmp_dir().join("scan");
        fs::write(&path, b"checked").unwrap();
        let file = open_regular(&path).unwrap();
        if !cfg!(target_os = "macos") {
            assert_eq!(descriptor_path(&file).unwrap(), None);
            return;
        }
        let name = PathBuf::from(format!("/dev/fd/{}", file.as_raw_fd()));
        // Race `n`: how many lookups of the others failed while the name was
        // given 5,000 times.
        let race = |n: u32| {
            let stop = AtomicBool::new(false);
            let failed = AtomicU32::new(0);
            let given = thread::scope(|s| {
                let _stop = Stop(&stop);
                for _ in 0..4 {
                    s.spawn(|| {
                        while !stop.load(Ordering::Relaxed) {
                            if fs::symlink_metadata(&name).is_err() {
                                failed.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    });
                }
                (0..5_000)
                    .filter(|_| descriptor_path(&file).ok().flatten().as_ref() == Some(&name))
                    .count()
            });
            assert_eq!(given, 5_000, "race {n}");
            failed.into_inner()
        };
        let raced = (1..=RACES).any(|n| {
            if n > 1 {
                thread::sleep(AGAIN);
            }
            race(n) > 0
        });
        assert!(
            raced,
            "no lookup of the others failed in {RACES} races: the race this test is about did not run"
        );
    }

    /// A FIFO renamed over the path between `open_regular`'s `lstat` and
    /// its open is opened without waiting (`O_NONBLOCK`) and refused by
    /// the check through the descriptor: the file
    /// returned is never the FIFO.
    #[test]
    fn p5_sec_11_open_regular_refuses_a_fifo_swapped_in_after_its_check() {
        use std::io::ErrorKind;

        let env = duscope_testkit::TestEnv::new();
        let dir = env.tmp_dir();
        let path = dir.join("scan");
        fs::write(&path, b"checked").unwrap();
        let fifo = dir.join("fifo");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        let swapped = open_checked(&path, || fs::rename(&fifo, &path).unwrap());
        let error = swapped.map(|_| ()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");
        assert_eq!(error.to_string(), "not a regular file");
        assert!(
            fs::symlink_metadata(&path).unwrap().file_type().is_fifo(),
            "the FIFO took the path"
        );
    }

    /// A data region placed before the end of the one before ends the
    /// count, and so does a hole placed at or before its region's start:
    /// a filesystem that answers so counts its first
    /// region once, never the same one again up to what was asked.
    #[test]
    fn p5_sec_11_a_region_placed_backwards_ends_the_count() {
        use std::cell::Cell;

        // SEEK_DATA from 0 finds 0, its hole is at 4096; from 4096 it
        // answers 0 again, before where the count stands.
        let asked = Cell::new(0);
        let backwards = |at: libc::off_t, whence: libc::c_int| {
            asked.set(asked.get() + 1);
            Ok(match (at, whence) {
                (_, libc::SEEK_DATA) => 0,
                (start, _) => start + 4096,
            })
        };
        assert_eq!(data_regions(backwards, 1 << 20).unwrap(), 4096);
        assert_eq!(asked.get(), 3);
        // A hole at the region's own start.
        let empty = |at: libc::off_t, _: libc::c_int| Ok(at);
        assert_eq!(data_regions(empty, 1 << 20).unwrap(), 0);
        // The rest of the file a hole.
        let hole = |_: libc::off_t, _: libc::c_int| Err(io::Error::from_raw_os_error(libc::ENXIO));
        assert_eq!(data_regions(hole, 1 << 20).unwrap(), 0);
    }

    /// On macOS the descriptor's name is given while a writer of the file
    /// moves its length between the two stats it is checked by: the name
    /// is compared on its type and inode only, so a planted file's owner
    /// cannot make it fail and send the open to the path. On Linux there is
    /// no name, never an error.
    #[test]
    fn p5_sec_11_a_length_moved_between_the_stats_keeps_the_name() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        use std::path::PathBuf;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::thread;

        let env = duscope_testkit::TestEnv::new();
        let path = env.tmp_dir().join("scan");
        fs::write(&path, b"checked").unwrap();
        let file = open_regular(&path).unwrap();
        if !cfg!(target_os = "macos") {
            assert_eq!(descriptor_path(&file).unwrap(), None);
            return;
        }
        let name = PathBuf::from(format!("/dev/fd/{}", file.as_raw_fd()));
        let stop = Arc::new(AtomicBool::new(false));
        let writer = {
            let (path, stop) = (path.clone(), Arc::clone(&stop));
            thread::spawn(move || {
                let grown = fs::OpenOptions::new().write(true).open(&path).unwrap();
                let mut len = 0;
                while !stop.load(Ordering::Relaxed) {
                    len = (len + 1) % 64;
                    grown.set_len(4096 + len).unwrap();
                }
            })
        };
        let (mut moved, mut given) = (0, 0);
        for _ in 0..5_000 {
            // The race the name met: the two stats disagree on the length.
            // (A lookup another process's makes fail for a moment is
            // passed over here; `descriptor_path` asks again.)
            if let Ok(lstat) = fs::symlink_metadata(&name) {
                let held = file.metadata().unwrap();
                assert_eq!(lstat.ino(), held.ino());
                if lstat.len() != held.len() {
                    moved += 1;
                }
            }
            if descriptor_path(&file).unwrap().as_ref() == Some(&name) {
                given += 1;
            }
        }
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        assert!(moved > 0, "the length never moved between two stats");
        assert_eq!(given, 5_000);
    }

    /// The peak is counted in bytes on both systems (Linux's KiB scaled):
    /// once 64 MiB has been written, the process has held at least that
    /// much, and the peak never falls.
    #[test]
    fn p5_sec_11_the_peak_counts_the_memory_held_in_bytes() {
        let before = peak_resident().unwrap();
        let held = vec![1u8; 64 << 20];
        let after = peak_resident().unwrap();
        assert!(held.iter().step_by(4096).all(|&b| b == 1));
        assert!(after >= before.max(64 << 20), "{before} then {after}");
    }
}
