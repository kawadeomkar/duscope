//! Calls both platforms make the same way: opening a directory to read and
//! raising the descriptor limit.

pub(crate) mod data;
mod identity;
pub(crate) mod output;
pub(crate) mod signal;
pub(crate) mod stamp;
pub(crate) mod system;
pub(crate) mod unlink;
pub(crate) mod winsize;

use std::ffi::{CStr, CString};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::thread;
use std::time::Duration;

use crate::{DirHandle, DirId};
use identity::{Listed, Reached};

/// The descriptor limit a scan asks for (spec: `min(hard, 65536)`).
const NOFILE_TARGET: libc::rlim_t = 65_536;

/// macOS refuses a soft limit above `OPEN_MAX` unless the kernel's
/// per-process maximum allows it; this is the retry when the target is
/// refused.
const OPEN_MAX: libc::rlim_t = 10_240;

/// How long a worker waits in total for a descriptor to free up before the
/// directory is recorded as unreadable with `EMFILE`.
const PARK_LIMIT: Duration = Duration::from_secs(2);

/// The most descriptors a walk keeps open (see [`DirFd`]).
const KEEP_MAX: usize = 1024;

/// The descriptor table a walk starts with: room for [`KEEP_MAX`] kept
/// descriptors beside the workers' own and the rest of the process.
const FD_TABLE: usize = 2 * KEEP_MAX;

/// Raises the soft `RLIMIT_NOFILE` to `min(hard, 65536)`, once per process,
/// lets the walk keep [`KEEP_MAX`] descriptors open, or half the limit it
/// ends at when that is less, and grows the descriptor table to hold
/// [`FD_TABLE`] of them. A refusal leaves the limit as it was: the walk then
/// parks workers on `EMFILE` instead.
///
/// Linux grows a process's table by doubling it from 64 entries, and when
/// the process has more than one thread each step waits for an RCU grace
/// period, during which no thread can open a descriptor: on bench-linux the
/// steps a walk took cost warm T1 18 ms (252.5 ms against 234.1 ms with the
/// table already grown). Grown here, before the first walk, the table never
/// grows during one.
pub(crate) fn raise_nofile_limit() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        raise();
        if let Some(limit) = nofile() {
            let soft = usize::try_from(limit.rlim_cur).unwrap_or(usize::MAX);
            KEEP_LIMIT.store(KEEP_MAX.min(soft / 2), Ordering::Relaxed);
            grow_fd_table(FD_TABLE.min(soft));
        }
    });
}

/// The soft descriptor limit, once [`raise_nofile_limit`] has raised it.
pub(crate) fn descriptor_limit() -> Option<usize> {
    raise_nofile_limit();
    nofile().map(|limit| usize::try_from(limit.rlim_cur).unwrap_or(usize::MAX))
}

/// Grows the descriptor table to at least `entries`, by placing a
/// descriptor at `entries - 1` and closing it: the table never shrinks.
fn grow_fd_table(entries: usize) {
    let Ok(last) = libc::c_int::try_from(entries.saturating_sub(1)) else {
        return;
    };
    let Ok(root) = open_dir(Path::new("/")) else {
        return;
    };
    // SAFETY: `root` is open; F_DUPFD_CLOEXEC returns a new descriptor at or
    // above `last`, or -1.
    let high = unsafe { libc::fcntl(root.as_raw_fd(), libc::F_DUPFD_CLOEXEC, last) };
    if high >= 0 {
        // SAFETY: `high` was just returned by fcntl and is owned by nothing
        // else.
        drop(unsafe { OwnedFd::from_raw_fd(high) });
    }
}

/// The descriptor limit, soft and hard.
fn nofile() -> Option<libc::rlimit> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid, writable rlimit for getrlimit to fill.
    (unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } == 0).then_some(limit)
}

/// Raises the soft limit, asking for [`OPEN_MAX`] where the target is
/// refused.
fn raise() {
    let Some(limit) = nofile() else {
        return;
    };
    for want in [NOFILE_TARGET, OPEN_MAX] {
        let want = want.min(limit.rlim_max);
        if limit.rlim_cur >= want {
            return;
        }
        let raised = libc::rlimit {
            rlim_cur: want,
            rlim_max: limit.rlim_max,
        };
        // SAFETY: `raised` is a valid rlimit that setrlimit only reads.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const raised) } == 0 {
            return;
        }
    }
}

/// Descriptors the walk keeps open now, in every walk of the process.
static KEPT: AtomicUsize = AtomicUsize::new(0);

/// How many descriptors the walk may keep: [`KEEP_MAX`], or half the soft
/// limit [`raise_nofile_limit`] ends at when that is less, leaving the other
/// half to the workers' own opens and the rest of the process; none before
/// it has run.
static KEEP_LIMIT: AtomicUsize = AtomicUsize::new(0);

/// The most descriptors kept at once, for the test that bounds it.
#[cfg(test)]
static KEPT_PEAK: AtomicUsize = AtomicUsize::new(0);

/// A directory's open descriptor. The walk keeps it in the directory's
/// handle while it reads the directory, so its stat batches reopen the
/// directory through it and each subdirectory opens relative to it: one
/// name looked up instead
/// of every directory from the root, and a directory whose path is longer
/// than `PATH_MAX` read. A subdirectory's handle holds it until that
/// subdirectory is opened, so it closes once the last one is. At most
/// [`KEEP_LIMIT`] are kept at once; a directory opened beyond it is not, and
/// its subdirectories open by path.
#[derive(Debug)]
pub(crate) struct DirFd {
    fd: OwnedFd,
    /// Whether it counts in [`KEPT`].
    kept: bool,
}

impl AsFd for DirFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl Drop for DirFd {
    fn drop(&mut self) {
        if self.kept {
            KEPT.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// The path as a C string. A path from a directory listing holds no NUL.
pub(crate) fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

/// The first 43 bytes of a valid `CACHEDIR.TAG`.
const CACHEDIR_SIGNATURE: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// Whether the directory at `dir` holds a valid `CACHEDIR.TAG`: a regular
/// file, not a link, that starts with the signature. One `lstat` answers
/// for a directory without a tag, the common case; a candidate is then
/// opened without blocking, so a FIFO of that name cannot stall the walk,
/// and checked again through the descriptor, so nothing swapped in after
/// the first check is read.
pub(crate) fn cachedir_tag(dir: &Path) -> bool {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let path = dir.join("CACHEDIR.TAG");
    let long_enough =
        |m: &std::fs::Metadata| m.is_file() && m.len() >= CACHEDIR_SIGNATURE.len() as u64;
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| long_enough(&m)) {
        return false;
    }
    let Ok(mut tag) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    else {
        return false;
    };
    let mut head = [0u8; 43];
    tag.metadata().is_ok_and(|m| long_enough(&m))
        && tag.read_exact(&mut head).is_ok()
        && &head == CACHEDIR_SIGNATURE
}

/// Reads the regular file at `path` whole, at most `cap` bytes; see the
/// crate's `read_regular`. A `stat` (an `lstat` without `follow`) answers
/// first, so a FIFO or a device is refused without being opened and a
/// FIFO's writer never sees a reader come and go; the file is then opened
/// without blocking and checked again through the descriptor, so nothing
/// swapped in after the first check is read.
pub(crate) fn read_regular(path: &Path, cap: u64, follow: bool) -> io::Result<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;

    let absent = || io::Error::new(io::ErrorKind::NotFound, "a symbolic link, not followed");
    let check = |meta: &std::fs::Metadata| {
        if meta.is_symlink() {
            Err(absent())
        } else if meta.is_dir() {
            Err(io::ErrorKind::IsADirectory.into())
        } else if !meta.is_file() {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ))
        } else if meta.len() > cap {
            Err(too_large(cap))
        } else {
            Ok(meta.len())
        }
    };
    check(&if follow {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    }?)?;
    let nofollow = if follow { 0 } else { libc::O_NOFOLLOW };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | nofollow)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) if !follow => absent(),
            _ => e,
        })?;
    let len = check(&file.metadata()?)?;
    read_capped(file, len, cap)
}

/// Reads `source` to its end into room for the `len` bytes it should hold,
/// refusing it once it gives more than `cap`: a file that grew after its
/// length was checked is refused, never truncated.
fn read_capped(source: impl io::Read, len: u64, cap: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;

    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    source.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_or(true, |read| read > cap) {
        return Err(too_large(cap));
    }
    Ok(bytes)
}

/// The refusal of a file longer than `cap` bytes.
fn too_large(cap: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        format!("more than {cap} bytes, the most read of this file"),
    )
}

/// Room for a name of up to `NAME_MAX` (255) bytes and its terminating NUL.
const NAME_BUF: usize = 256;

/// Calls `f` with `name` as a NUL-terminated C string, built on the stack:
/// the per-entry calls take a name for every entry they read, and a heap
/// allocation each would cost more than the copy. A name longer than any
/// filesystem allows still works, through the heap.
pub(crate) fn with_c_name<R>(
    name: &[u8],
    f: impl FnOnce(&std::ffi::CStr) -> io::Result<R>,
) -> io::Result<R> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    if name.len() >= NAME_BUF {
        return f(&CString::new(name).map_err(|_| invalid())?);
    }
    let mut buf = [0u8; NAME_BUF];
    buf[..name.len()].copy_from_slice(name);
    f(std::ffi::CStr::from_bytes_with_nul(&buf[..=name.len()]).map_err(|_| invalid())?)
}

/// How a directory is opened to read: never through a final symlink, so a
/// directory replaced by one after it was listed fails (`ENOTDIR`) rather
/// than leading the walk elsewhere.
const OPEN_DIR: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Opens `path` for reading its entries; see [`open_at`].
pub(crate) fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    open_at(None, &c_path(path)?)
}

/// Opens `path` for reading its entries, relative to the directory open on
/// `dir` or else to the working directory. `openat`, not `open`: musl's
/// `open` follows every `O_CLOEXEC` open with an `fcntl`. On `EMFILE` or
/// `ENFILE` the worker parks, retrying with a growing pause, for up to two
/// seconds.
fn open_at(dir: Option<BorrowedFd<'_>>, path: &CStr) -> io::Result<OwnedFd> {
    open_with(dir, path, OPEN_DIR)
}

/// [`open_at`] with `flags` in place of [`OPEN_DIR`]: the sweep of a scan
/// that followed symbolic links opens the pieces of a long path through
/// them.
pub(crate) fn open_with(
    dir: Option<BorrowedFd<'_>>,
    path: &CStr,
    flags: libc::c_int,
) -> io::Result<OwnedFd> {
    let dir = dir.map_or(libc::AT_FDCWD, |dir| dir.as_raw_fd());
    // SAFETY: `dir` is open for the borrow or is AT_FDCWD, and `path` is a
    // NUL-terminated C string that outlives the call.
    parked(|| unsafe { libc::openat(dir, path.as_ptr(), flags) })
}

/// Opens `dir` to read it, and reads it only if it is the directory its
/// parent listed ([`listed`]): by its name relative to its parent's
/// descriptor while the walk keeps that, and otherwise below the nearest
/// directory on the way that the walk holds open ([`open_unkept`]). The
/// descriptor is kept in the handle while fewer than [`KEEP_LIMIT`] are; the
/// root's always is, for the whole walk, so that what is opened below it is
/// opened from it and its path is never looked up again. A directory that
/// is not the one listed, or that something else has taken the place of,
/// on the way or at its name, is `ENOENT`, vanished ([`as_listed`]).
///
/// The root of a checked walk
/// ([`WalkOptions::held_root`](crate::WalkOptions::held_root)) was
/// opened through descriptors before the walk
/// ([`CheckedDir::hold`](crate::CheckedDir::hold)), and is read through that
/// descriptor.
pub(crate) fn open_handle(dir: &DirHandle) -> io::Result<Arc<DirFd>> {
    if dir.checked
        && dir.id() == DirId::ROOT
        && let Some(fd) = dir.kept_fd()
    {
        return Ok(fd);
    }
    let fd = match dir.take_parent_fd() {
        Some(parent) => open_by_name(parent.as_fd(), dir),
        None => open_unkept(dir),
    }
    .map_err(|e| as_listed(e, dir))?;
    let limit = KEEP_LIMIT.load(Ordering::Relaxed);
    let kept = KEPT
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < limit).then_some(n + 1)
        })
        .is_ok();
    #[cfg(test)]
    KEPT_PEAK.fetch_max(KEPT.load(Ordering::Relaxed), Ordering::Relaxed);
    let fd = Arc::new(DirFd { fd, kept });
    if kept || dir.parent().is_none() {
        dir.keep_fd(Arc::clone(&fd));
    }
    Ok(fd)
}

/// Opens `dir` again, for a stat batch: as `.` relative to the descriptor
/// the walk keeps for it, so the batch reads the directory that was listed,
/// and as [`open_unkept`] opens it when none is kept; either way checked to
/// be the directory its parent listed. Each batch reads through a
/// descriptor of its own: in a process with more than one thread, every
/// call through a descriptor takes and drops a reference on the open file
/// behind it, and the workers reading one directory's batches through the
/// one kept descriptor slowed warm T3, a directory of 1,000,000 files, by 4%
/// on bench-linux.
pub(crate) fn reopen(dir: &DirHandle) -> io::Result<OwnedFd> {
    match dir.kept_fd() {
        Some(kept) => {
            let fd = open_at(Some(kept.as_fd()), c".")?;
            listed(fd, dir, Reached::Name(kept.as_fd(), b"."))
        }
        None => open_unkept(dir).map_err(|e| as_listed(e, dir)),
    }
}

/// Opens `dir` by its name relative to `parent`, its parent's descriptor,
/// never through a final symlink, and checks it is the directory listed.
fn open_by_name(parent: BorrowedFd<'_>, dir: &DirHandle) -> io::Result<OwnedFd> {
    let name = dir.name().as_bytes();
    if !crate::names::one_component(name) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let fd = with_c_name(name, |name| open_at(Some(parent), name))?;
    listed(fd, dir, Reached::Name(parent, name))
}

/// The most bytes of a path opened in one piece below a directory's
/// descriptor: `PATH_MAX` with its terminating NUL.
#[allow(clippy::cast_sign_loss)] // PATH_MAX is 1,024 on macOS and 4,096 on Linux
const PIECE_BYTES: usize = libc::PATH_MAX as usize - 1;

/// Where [`open_unkept`] starts: a descriptor the walk keeps, or one it
/// opened for the purpose.
enum Start {
    Kept(Arc<DirFd>),
    Opened(OwnedFd),
}

impl Start {
    fn fd(&self) -> BorrowedFd<'_> {
        match self {
            Start::Kept(fd) => fd.as_fd(),
            Start::Opened(fd) => fd.as_fd(),
        }
    }
}

/// Opens `dir`, whose parent's descriptor the walk does not hold (it was
/// opened past [`KEEP_LIMIT`], or has been read already): by the names from
/// the nearest directory on the way that the walk holds open (one it is
/// reading, or the root, held for the whole walk) down to `dir`; where
/// none is held below the start of the path, from that start opened by its
/// path ([`checked_by_path`]: a directory reached through a link under
/// `--follow-symlinks`, or the root of a walk that could not keep it).
///
/// The names are opened as paths of up to [`PIECE_BYTES`] at a time, never
/// through a symbolic link in any component ([`open_no_links`]), and the
/// directory at the end of each piece is checked to be the one listed there
/// ([`listed`]): a directory on the way swapped for a link fails the open,
/// one swapped for another directory, moved or mounted on since fails the
/// check, neither leads the walk elsewhere, and a directory deeper than
/// `PATH_MAX` below the start is read whole. An automount point the walk
/// enters is a piece of its own, opened by its name from its parent's
/// checked descriptor.
fn open_unkept(dir: &DirHandle) -> io::Result<OwnedFd> {
    if dir.base.is_some() {
        return checked_by_path(dir);
    }
    // The directories to open, from `dir` up to the start.
    let mut below = vec![dir];
    let mut at = dir;
    let start = loop {
        // Only a handle that starts a path has no parent.
        let Some(parent) = at.parent() else {
            return Err(io::Error::from_raw_os_error(libc::ENOENT));
        };
        if let Some(fd) = parent.kept_fd() {
            break Start::Kept(fd);
        }
        if parent.base.is_some() {
            break Start::Opened(checked_by_path(parent)?);
        }
        below.push(parent);
        at = parent;
    };
    let mut from = start;
    let mut down = below.iter().rev().peekable();
    while let Some(&first) = down.next() {
        let name = first.name().as_bytes();
        if !crate::names::one_component(name) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let mut end = first;
        let mut path = name.to_vec();
        while let Some(&&next) = down.peek() {
            let name = next.name().as_bytes();
            if first.automount
                || next.automount
                || path.len() + 1 + name.len() > PIECE_BYTES
                || !crate::names::one_component(name)
            {
                break;
            }
            path.push(b'/');
            path.extend_from_slice(name);
            end = next;
            down.next();
        }
        let (fd, reached) = if std::ptr::eq(end, first) {
            let fd = with_c_name(&path, |path| open_at(Some(from.fd()), path))?;
            (fd, Reached::Name(from.fd(), &path))
        } else {
            let fd = open_no_links(Some(from.fd()), &path)?;
            (fd, Reached::Path(Some(from.fd()), &path))
        };
        let fd = listed(fd, end, reached)?;
        from = Start::Opened(fd);
    }
    match from {
        Start::Opened(fd) => Ok(fd),
        // `below` holds `dir`, so at least one piece was opened.
        Start::Kept(_) => Err(io::Error::from_raw_os_error(libc::ENOENT)),
    }
}

/// Opens the directory at `path`, relative to the directory open on `from`
/// or else from `/`, as [`OPEN_DIR`] does, following no symbolic link in
/// any component: a link on the way fails the open, with `ELOOP`, wherever
/// it leads. macOS opens with `O_NOFOLLOW_ANY` where the kernel honours it
/// (macOS 11, duscope's floor), Linux with `openat2(2)` and
/// `RESOLVE_NO_SYMLINKS` where the kernel has it (5.6) and no seccomp filter
/// refuses it ([`super::linux::openat2`]); elsewhere each name is opened on
/// its own relative to the one before, with `O_NOFOLLOW`
/// ([`one_name_at_a_time`], where a link is `ENOTDIR`).
fn open_no_links(from: Option<BorrowedFd<'_>>, path: &[u8]) -> io::Result<OwnedFd> {
    #[cfg(target_os = "macos")]
    if let Some(flag) = no_link_flag() {
        return with_c_name(path, |path| {
            open_with(from, path, (OPEN_DIR & !libc::O_NOFOLLOW) | flag)
        });
    }
    #[cfg(target_os = "linux")]
    if let Some(opened) = with_c_name(path, |path| {
        Ok(super::linux::openat2::no_links(from, path, OPEN_DIR))
    })? {
        return opened;
    }
    one_name_at_a_time(from, path)
}

/// [`open_no_links`] where the kernel offers no open that refuses a link on
/// the way: each name of `path` opened relative to the directory before it,
/// the first relative to `from`, or to `/` for an absolute path, with
/// `O_NOFOLLOW` and `O_DIRECTORY`; the last to read ([`OPEN_DIR`]), every
/// one before it to pass through ([`PASS_THROUGH`]), as a lookup by path
/// passes through it. A link on the way is `ENOTDIR`: given `O_DIRECTORY`
/// with `O_NOFOLLOW`, Linux and macOS both check for a directory first.
fn one_name_at_a_time(from: Option<BorrowedFd<'_>>, path: &[u8]) -> io::Result<OwnedFd> {
    let mut names = path
        .split(|&byte| byte == b'/')
        .filter(|name| !name.is_empty())
        .peekable();
    let flags = |last: bool| if last { OPEN_DIR } else { PASS_THROUGH };
    let mut at = match path.first() {
        Some(b'/') => Some(open_with(None, c"/", flags(names.peek().is_none()))?),
        _ => None,
    };
    while let Some(name) = names.next() {
        let dir = at.as_ref().map(AsFd::as_fd).or(from);
        let flags = flags(names.peek().is_none());
        at = Some(with_c_name(name, |name| open_with(dir, name, flags))?);
    }
    at.ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))
}

/// How [`one_name_at_a_time`] opens each directory on the way to the one it
/// reads: never through a symbolic link, and to pass through it only, which
/// asks for search permission on it and none to read it, as a lookup by
/// path does: so a directory that may be searched but not listed (mode
/// 0711) is passed through. On Linux as a path only (`O_PATH`), which
/// serves as the directory of the next `openat`; on macOS for search only
/// (`O_SEARCH`, from macOS 13). macOS takes this route only where the
/// kernel does not honour `O_NOFOLLOW_ANY` (before macOS 11, a build from
/// crates.io), where `O_SEARCH`'s bit is no flag, so each such directory is
/// opened to read and needs read permission. The limit docs/limits.md gives
/// for macOS 11 and 12 is the hold's ([`unlink`]), not this route's.
#[cfg(target_os = "linux")]
const PASS_THROUGH: libc::c_int =
    libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

#[cfg(not(target_os = "linux"))]
const PASS_THROUGH: libc::c_int =
    libc::O_SEARCH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Opens `dir`, a handle that starts a path (the root, a directory reached
/// through a link under `--follow-symlinks`), by that path, and checks it is
/// the directory its entry was read from ([`listed`]): a link's resolved
/// target, and the root of a checked walk
/// ([`WalkOptions::held_root`](crate::WalkOptions::held_root)), with no
/// symbolic link followed in any component ([`open_no_links`]); the root of
/// a walk that does not hold it, as its caller spelled it, links on the way
/// followed as when its entry was read.
fn checked_by_path(dir: &DirHandle) -> io::Result<OwnedFd> {
    let path = dir.path();
    let path = path.as_os_str().as_bytes();
    if dir.checked || dir.parent().is_some() {
        let fd = open_no_links(None, path)?;
        listed(fd, dir, Reached::Path(None, path))
    } else {
        let fd = with_c_name(path, |path| open_at(None, path))?;
        listed(fd, dir, Reached::Followed)
    }
}

/// The flag an open adds so that no link in any component is followed:
/// macOS's `O_NOFOLLOW_ANY`, `None` where the kernel does not honour it.
#[cfg(target_os = "macos")]
fn no_link_flag() -> Option<libc::c_int> {
    #[cfg(test)]
    if NO_LINK_OPEN_REFUSED.load(Ordering::Relaxed) {
        return None;
    }
    super::macos::nofollow::nofollow_any()
}

/// Test builds: no open that refuses a link on the way is to be had, so
/// [`open_no_links`] opens one name at a time. On Linux `openat2` answers
/// `EPERM`, as under a seccomp filter that refuses it, and the process stops
/// asking for it ([`super::linux::openat2`]; a kernel before 5.6 answers
/// `ENOSYS`, which takes the same route); on macOS `O_NOFOLLOW_ANY` is taken
/// as not honoured, as before macOS 11. It is the process's: set only in a
/// child process (`listed_tests`).
#[cfg(test)]
pub(in crate::platform) static NO_LINK_OPEN_REFUSED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Linux has no such flag: [`open_no_links`] asks `openat2(2)` instead.
#[cfg(all(test, target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)] // macOS's is `None` where unsupported
fn no_link_flag() -> Option<libc::c_int> {
    Some(0)
}

/// [`open_no_links`] of `path`, an absolute path; with no flag, as from a
/// macOS kernel that does not honour `O_NOFOLLOW_ANY`, refused (`ENOTSUP`),
/// unopened, as a checked walk's open by path was before it could open one
/// name at a time.
#[cfg(test)]
fn open_no_link(path: &Path, flag: Option<libc::c_int>) -> io::Result<OwnedFd> {
    if flag.is_none() {
        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
    }
    open_no_links(None, path.as_os_str().as_bytes())
}

/// The error of an open of `dir` as the walk records it: for a directory
/// its parent listed, [`changed`]; the root, which no listing gave, keeps
/// its error.
fn as_listed(error: io::Error, dir: &DirHandle) -> io::Error {
    if dir.parent().is_some() {
        changed(error)
    } else {
        error
    }
}

/// The error of an open of a directory a listing gave: a name on the way
/// that is no longer a directory, its own included, is the tree changed
/// since the listing, and the directory vanished (`ENOENT`), as one that
/// fails its identity check ([`listed`]): a symbolic link (`ELOOP`, or
/// `ENOTDIR` from an open of one name, which checks for a directory
/// first) or a file (`ENOTDIR`). No such open follows a link, so
/// `ELOOP` means nothing else.
fn changed(error: io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(libc::ELOOP | libc::ENOTDIR) => io::Error::from_raw_os_error(libc::ENOENT),
        _ => error,
    }
}

/// `fd`, when the directory open on it, reached by `reached`, is the one
/// `dir`'s entry was read from ([`identity::accepts`]); else `ENOENT`, as a
/// directory that vanished after it was listed: one swapped for another,
/// moved, or mounted on since.
fn listed(fd: OwnedFd, dir: &DirHandle, reached: Reached<'_>) -> io::Result<OwnedFd> {
    let listed = Listed {
        dev: dir.dev,
        ino: dir.ino,
        mnt_id: dir.mnt_id,
        mount_root: dir.mount_root,
        automount: dir.automount,
    };
    is_listed(fd, &listed, reached)
}

/// `fd` when the directory open on it, reached by `reached`, is the one
/// `listed` was read from; else `ENOENT`.
fn is_listed(fd: OwnedFd, listed: &Listed, reached: Reached<'_>) -> io::Result<OwnedFd> {
    let opened = identity::Opened {
        fd: fd.as_fd(),
        reached,
    };
    if identity::accepts(listed, &opened)? {
        Ok(fd)
    } else {
        Err(io::Error::from_raw_os_error(libc::ENOENT))
    }
}

/// The device and inode of `path`, a final link not followed, as a listing
/// reads an entry's (on macOS the volume's own device and the file id): the
/// identity of a test's handle of a directory no listing gave.
#[cfg(test)]
pub(crate) fn ident_of_path(path: &Path) -> (u64, u64) {
    #[cfg(target_os = "macos")]
    return super::macos::ident::of_path(path).unwrap_or((0, 0));
    #[cfg(not(target_os = "macos"))]
    {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::symlink_metadata(path).map_or((0, 0), |meta| (meta.dev(), meta.ino()))
    }
}

/// Opens the directory `entry` of `dir` to read, relative to a descriptor
/// of `dir` ([`reopen`]) and without following a link, and checks it is
/// the directory `entry` was read from ([`identity::accepts`]; with
/// `automount`, an automount point the walk enters), else `ENOENT`, as for
/// anything else at its name ([`changed`]): how a checked walk reads the
/// volume of a directory it enters through descriptors.
pub(crate) fn open_child(
    dir: &DirHandle,
    entry: &crate::Entry,
    automount: bool,
) -> io::Result<OwnedFd> {
    let name = entry.name.as_bytes();
    if !crate::names::one_component(name) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let parent = reopen(dir)?;
    let fd = with_c_name(name, |c_name| open_at(Some(parent.as_fd()), c_name)).map_err(changed)?;
    is_listed(
        fd,
        &listed_entry(entry, automount),
        Reached::Name(parent.as_fd(), name),
    )
}

/// Opens the directory `entry`, which a link the walk followed under
/// `--follow-symlinks` leads to, by `target`, the path the link resolved
/// to, with no link followed in any component ([`open_no_links`]), and
/// checks it is the directory `entry` was read from, else `ENOENT`: how a
/// checked walk reads the volume such a directory is on, never through the
/// link's own name.
pub(crate) fn open_target(
    target: &Path,
    entry: &crate::Entry,
    automount: bool,
) -> io::Result<OwnedFd> {
    let target = target.as_os_str().as_bytes();
    let fd = open_no_links(None, target).map_err(changed)?;
    is_listed(
        fd,
        &listed_entry(entry, automount),
        Reached::Path(None, target),
    )
}

/// What the listing read of the directory `entry`; with `automount`, an
/// automount point the walk enters.
fn listed_entry(entry: &crate::Entry, automount: bool) -> Listed {
    Listed {
        dev: entry.dev,
        ino: entry.ino,
        mnt_id: entry.mnt_id,
        mount_root: entry.flags.contains(crate::Flags::MOUNT_ROOT),
        automount,
    }
}

/// The descriptor `open` returns, retrying on `EINTR` and parking on
/// `EMFILE` or `ENFILE` with a growing pause, for up to [`PARK_LIMIT`] in
/// all, until another worker closes one.
pub(in crate::platform) fn parked(mut open: impl FnMut() -> libc::c_int) -> io::Result<OwnedFd> {
    let mut parked = Duration::ZERO;
    let mut pause = Duration::from_millis(1);
    loop {
        #[cfg(test)]
        calls::other();
        let fd = open();
        if fd >= 0 {
            // SAFETY: `fd` was just returned by `open` and is owned by
            // nothing else.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::EMFILE | libc::ENFILE) if parked < PARK_LIMIT => {
                thread::sleep(pause);
                parked += pause;
                pause = (pause * 2).min(Duration::from_millis(100));
            }
            _ => return Err(error),
        }
    }
}

/// `statvfs(3)` of the filesystem holding `path`.
pub(crate) fn statvfs(path: &CStr) -> io::Result<libc::statvfs> {
    let mut buf = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated and `buf` is writable for one
    // `struct statvfs`.
    if unsafe { libc::statvfs(path.as_ptr(), buf.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded, so it filled the struct.
    Ok(unsafe { buf.assume_init() })
}

/// `fstat(2)` of the file open on `fd`.
#[cfg(target_os = "macos")]
pub(crate) fn fstat(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is open for the borrow and `stat` is writable for one
    // `struct stat`.
    retry(|| unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) })?;
    // SAFETY: fstat succeeded, so it filled the struct.
    Ok(unsafe { stat.assume_init() })
}

/// `fstatvfs(3)` of the filesystem holding the file open on `fd`.
pub(crate) fn fstatvfs(fd: BorrowedFd<'_>) -> io::Result<libc::statvfs> {
    let mut buf = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `fd` is open for the borrow and `buf` is writable for one
    // `struct statvfs`.
    if unsafe { libc::fstatvfs(fd.as_raw_fd(), buf.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatvfs succeeded, so it filled the struct.
    Ok(unsafe { buf.assume_init() })
}

/// Whether this process may create entries in the directory `path`
/// (`access(2)` with `W_OK`): whether the Trash can move an entry out of
/// it, or make its own directories in it.
#[cfg(target_os = "linux")]
pub(crate) fn writable(path: &Path) -> bool {
    let Ok(c_path) = c_path(path) else {
        return false;
    };
    // SAFETY: `c_path` is NUL-terminated and lives across the call.
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
}

/// Whether the volume holding `path` is mounted read-only.
pub(crate) fn read_only(path: &Path) -> io::Result<bool> {
    let vfs = statvfs(&c_path(path)?)?;
    Ok(vfs.f_flag & libc::ST_RDONLY != 0)
}

/// Whether the volume holding the file open on `fd` is mounted read-only.
pub(crate) fn fd_read_only(fd: BorrowedFd<'_>) -> io::Result<bool> {
    let vfs = fstatvfs(fd)?;
    Ok(vfs.f_flag & libc::ST_RDONLY != 0)
}

/// Retries a call that returns -1 with `errno` on `EINTR`.
fn retry(mut call: impl FnMut() -> libc::c_int) -> io::Result<()> {
    loop {
        if call() == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// `fstatat(2)`'s flags: never follow a final symlink, and on Linux never
/// trigger an automount.
#[cfg(target_os = "linux")]
const STAT_FLAGS: libc::c_int = libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT;
#[cfg(not(target_os = "linux"))]
const STAT_FLAGS: libc::c_int = libc::AT_SYMLINK_NOFOLLOW;

/// `fstatat(2)` of `name` in the directory open on `dir`, not following a
/// final symlink.
pub(crate) fn lstat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<libc::stat> {
    #[cfg(test)]
    calls::entry();
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `dir` is open for the borrow, `name` is NUL-terminated, and
    // `stat` is writable for one `struct stat`.
    retry(|| unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            STAT_FLAGS,
        )
    })?;
    // SAFETY: fstatat succeeded, so it filled the struct.
    Ok(unsafe { stat.assume_init() })
}

/// `lstat(2)` of `path`.
pub(crate) fn lstat(path: &CStr) -> io::Result<libc::stat> {
    #[cfg(test)]
    calls::entry();
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `path` is NUL-terminated and `stat` is writable for one
    // `struct stat`.
    retry(|| unsafe { libc::lstat(path.as_ptr(), stat.as_mut_ptr()) })?;
    // SAFETY: lstat succeeded, so it filled the struct.
    Ok(unsafe { stat.assume_init() })
}

/// The names in the directory open on `dir`, without `.` and `..`; see
/// [`each_name`].
pub(crate) fn list_names(dir: BorrowedFd<'_>) -> io::Result<Vec<crate::NameRef>> {
    let mut names = Vec::new();
    each_name(dir, &mut |name| names.push(name))?;
    Ok(names)
}

/// The names of the entries of `dir`, a directory of the walk open on
/// `fd`; see [`each_walk_name`].
pub(crate) fn walk_names(
    fd: BorrowedFd<'_>,
    dir: &DirHandle,
    refused: &mut Vec<crate::ScanError>,
) -> io::Result<Vec<crate::NameRef>> {
    let mut names = Vec::new();
    each_walk_name(fd, dir, &mut |name| names.push(name), refused)?;
    Ok(names)
}

/// [`each_name`] for the walk's listing of `dir`, open on `fd`: a name that
/// is not one path component ([`crate::names`]) is never given to `each`,
/// and becomes an error in `refused` instead, with a warning.
pub(crate) fn each_walk_name(
    fd: BorrowedFd<'_>,
    dir: &DirHandle,
    each: &mut dyn FnMut(crate::NameRef),
    refused: &mut Vec<crate::ScanError>,
) -> io::Result<()> {
    each_name(fd, &mut |name| walk_name(dir, name, each, refused))
}

/// Gives `name`, from the listing of `dir`, to `each` when it is one path
/// component ([`crate::names`]), and an error to `refused` when not.
fn walk_name(
    dir: &DirHandle,
    name: crate::NameRef,
    each: &mut dyn FnMut(crate::NameRef),
    refused: &mut Vec<crate::ScanError>,
) {
    if crate::names::one_component(name.as_bytes()) {
        each(name);
    } else {
        refused.push(crate::names::refused(dir, name.as_bytes()));
    }
}

/// Calls `each` with the name of every entry in the directory open on
/// `dir`, without `.` and `..`, read with `readdir` through a duplicate of
/// the descriptor, so the listing is of the directory the descriptor holds,
/// not of whatever its path names by now. The listing starts from the
/// beginning, wherever an earlier read of the descriptor left off.
pub(crate) fn each_name(
    dir: BorrowedFd<'_>,
    each: &mut dyn FnMut(crate::NameRef),
) -> io::Result<()> {
    // SAFETY: `dir` is open for the borrow; F_DUPFD_CLOEXEC returns a new
    // descriptor or -1. The duplicate waits for a free descriptor as an
    // open does.
    let dup =
        parked(|| unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) })?.into_raw_fd();
    // SAFETY: `dup` is a descriptor this function owns; fdopendir takes it
    // over on success, and on failure it is closed here.
    let stream = unsafe { libc::fdopendir(dup) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: fdopendir failed, so `dup` is still ours to close.
        unsafe { libc::close(dup) };
        return Err(error);
    }
    // SAFETY: `stream` is live; the duplicate shares the descriptor's
    // offset, which a bulk read may have moved.
    unsafe { libc::rewinddir(stream) };
    let result = loop {
        set_errno(0);
        // SAFETY: `stream` is a live directory stream until closedir below.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            break if error.raw_os_error() == Some(0) {
                Ok(())
            } else {
                Err(error)
            };
        }
        // SAFETY: readdir returned a valid entry whose d_name is
        // NUL-terminated and lives until the next readdir call.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            each(crate::NameRef::new(name));
        }
    };
    // SAFETY: `stream` came from fdopendir and is closed once.
    unsafe { libc::closedir(stream) };
    result
}

/// Sets the calling thread's `errno`.
fn set_errno(value: libc::c_int) {
    // SAFETY: the errno location is the calling thread's own int.
    unsafe {
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = value;
        }
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = value;
        }
    }
}

/// Per-thread counts of the system calls the providers make, for the tests
/// that count them: bulk reads, reads of one entry, and every other call
/// a walk makes per directory (opening it, duplicating its descriptor).
#[cfg(test)]
// Only the macOS tests count bulk reads.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) mod calls {
    use std::cell::Cell;

    thread_local! {
        pub(crate) static BULK: Cell<usize> = const { Cell::new(0) };
        pub(crate) static ENTRY: Cell<usize> = const { Cell::new(0) };
        pub(crate) static OTHER: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn bulk() {
        BULK.with(|n| n.set(n.get() + 1));
    }

    pub(crate) fn entry() {
        ENTRY.with(|n| n.set(n.get() + 1));
    }

    pub(crate) fn other() {
        OTHER.with(|n| n.set(n.get() + 1));
    }

    /// This thread's counts so far: (bulk, entry, other).
    pub(crate) fn now() -> (usize, usize, usize) {
        (
            BULK.with(Cell::get),
            ENTRY.with(Cell::get),
            OTHER.with(Cell::get),
        )
    }
}

#[cfg(test)]
mod listed_tests;

#[cfg(test)]
mod tests {
    use std::ffi::CStr;
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::{Duration, Instant};

    use duscope_testkit::TestEnv;

    use std::os::fd::AsFd;

    #[cfg(target_os = "linux")]
    use super::FD_TABLE;
    use super::{
        KEEP_LIMIT, KEPT, KEPT_PEAK, NOFILE_TARGET, OPEN_MAX, list_names, open_at, open_dir,
        raise_nofile_limit, read_capped, read_regular, with_c_name,
    };
    use crate::{DirHandle, NameRef, STAT_BATCH, ScanEvent, WalkOptions, walk};

    /// The directory the child process opens under a full descriptor table.
    const CHILD_DIR: &str = "DUSCOPE_TEST_EMFILE_DIR";

    /// The tree the child process walks under a low descriptor limit.
    const KEEP_DIR: &str = "DUSCOPE_TEST_KEEP_DIR";

    /// What a walk of `root` met: entries, entry errors, and directories
    /// closed with an error.
    fn walk_counts(root: &Path, opts: &WalkOptions) -> (usize, usize, Vec<i32>) {
        let (mut entries, mut errors, mut unreadable) = (0, 0, Vec::new());
        walk(root, opts, |event| match event {
            ScanEvent::Entry(_) => entries += 1,
            ScanEvent::Error(_) => errors += 1,
            ScanEvent::DirClosed {
                errno: Some(errno), ..
            } => unreadable.push(errno),
            _ => {}
        })
        .unwrap();
        (entries, errors, unreadable)
    }

    fn nofile() -> libc::rlimit {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` is a valid, writable rlimit for getrlimit to fill.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) },
            0
        );
        limit
    }

    #[test]
    fn p1_walk_02_the_descriptor_limit_is_raised() {
        raise_nofile_limit();
        let limit = nofile();
        // The raise asks for 65,536 and, where that is refused (macOS above
        // OPEN_MAX), for OPEN_MAX; never above the hard limit.
        let floor = limit.rlim_max.min(NOFILE_TARGET).min(OPEN_MAX);
        assert!(
            limit.rlim_cur >= floor,
            "soft limit {} below {floor}",
            limit.rlim_cur
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn p1_walk_02_the_descriptor_table_is_grown_before_a_walk() {
        raise_nofile_limit();
        // The table's size, which never shrinks.
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let size: usize = status
            .lines()
            .find_map(|line| line.strip_prefix("FDSize:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let soft = usize::try_from(nofile().rlim_cur).unwrap();
        assert!(size >= FD_TABLE.min(soft), "a table of {size} descriptors");
    }

    #[test]
    fn p1_walk_02_emfile_parks_until_a_descriptor_frees() {
        // The descriptor table is filled in a child process: in this one,
        // the tests running beside it would fail with EMFILE.
        let env = TestEnv::new();
        let child = "platform::posix::tests::p1_walk_02_emfile_child_process";
        let out = env
            .command(std::env::current_exe().unwrap())
            .args(["--exact", child, "--ignored", "--test-threads", "1"])
            .env(CHILD_DIR, env.tmp_dir())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains("1 passed"),
            "the child did not run: {stdout}"
        );
    }

    #[test]
    #[ignore = "run in a child process by p1_walk_02_emfile_parks_until_a_descriptor_frees"]
    fn p1_walk_02_emfile_child_process() {
        // `--ignored` runs (the platform job) reach it without its parent.
        let Some(dir) = std::env::var_os(CHILD_DIR).map(PathBuf::from) else {
            return;
        };
        let dir_fd = open_dir(&dir).unwrap();
        let mut limit = nofile();
        limit.rlim_cur = limit.rlim_cur.min(64);
        // SAFETY: `limit` is a valid rlimit that setrlimit only reads.
        assert_eq!(
            unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) },
            0
        );
        let mut held = Vec::new();
        let full = loop {
            match File::open("/dev/null") {
                Ok(file) => held.push(file),
                Err(e) => break e,
            }
        };
        assert_eq!(full.raw_os_error(), Some(libc::EMFILE));
        let opener = thread::spawn(move || {
            let start = Instant::now();
            (open_dir(&dir).map(drop), start.elapsed())
        });
        thread::sleep(Duration::from_millis(200));
        held.pop();
        let (result, waited) = opener.join().unwrap();
        result.expect("the open parked until a descriptor freed, then succeeded");
        assert!(waited >= Duration::from_millis(150), "it waited {waited:?}");
        // Fill the table again: listing through a held descriptor needs a
        // duplicate, which parks the same way.
        let full = loop {
            match File::open("/dev/null") {
                Ok(file) => held.push(file),
                Err(e) => break e,
            }
        };
        assert_eq!(full.raw_os_error(), Some(libc::EMFILE));
        let listing = thread::spawn(move || {
            let start = Instant::now();
            (list_names(dir_fd.as_fd()).map(drop), start.elapsed())
        });
        thread::sleep(Duration::from_millis(200));
        held.pop();
        let (result, waited) = listing.join().unwrap();
        result.expect("the duplicate parked until a descriptor freed, then succeeded");
        assert!(waited >= Duration::from_millis(150), "it waited {waited:?}");
    }

    #[test]
    fn p1_walk_02_a_tree_deeper_than_path_max_is_read_whole() {
        // Each directory opens relative to its parent's descriptor, so the
        // length of its path never reaches the kernel; opened by path, the
        // levels past PATH_MAX would be unreadable with ENAMETOOLONG. The
        // tree is made the same way, as no path to its bottom can be opened.
        let env = TestEnv::new();
        let root = env.tmp_dir().join("deep");
        std::fs::create_dir(&root).unwrap();
        let name = [b'd'; 200]
            .iter()
            .chain(b"\0")
            .copied()
            .collect::<Vec<u8>>();
        let name = CStr::from_bytes_with_nul(&name).unwrap();
        let levels = usize::try_from(libc::PATH_MAX).unwrap() / 200 + 4;
        let mut dir = open_dir(&root).unwrap();
        for _ in 0..levels {
            // SAFETY: `dir` is open and `name` is NUL-terminated.
            assert_eq!(
                unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) },
                0
            );
            dir = open_at(Some(dir.as_fd()), name).unwrap();
        }
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC;
        // SAFETY: `dir` is open and the name is NUL-terminated; the mode is
        // the variadic argument O_CREAT reads.
        let file = unsafe { libc::openat(dir.as_raw_fd(), c"bottom".as_ptr(), flags, 0o644) };
        assert!(file >= 0, "{}", io::Error::last_os_error());
        // SAFETY: `file` was just opened and is owned by nothing else.
        drop(unsafe { OwnedFd::from_raw_fd(file) });

        let (entries, errors, unreadable) = walk_counts(&root, &WalkOptions::default());
        assert!(
            unreadable.is_empty(),
            "directories closed with {unreadable:?}"
        );
        assert_eq!(errors, 0);
        // The root, each level and the file.
        assert_eq!(entries, levels + 2);
    }

    #[test]
    fn p1_walk_02_stat_batches_read_the_directory_that_was_listed() {
        // The directory is swapped for another after its read: a stat batch
        // still reads the one listed, through the descriptor kept for it.
        let env = TestEnv::new();
        let dir = env.tmp_dir().join("wide");
        std::fs::create_dir(&dir).unwrap();
        for i in 0..STAT_BATCH + 10 {
            File::create(dir.join(format!("f{i}"))).unwrap();
        }
        let provider = crate::platform::native().unwrap();
        let handle = DirHandle::detached(&dir, 0);
        // One worker: on macOS the probe that may switch to the stat queue
        // runs only with more.
        let opts = WalkOptions {
            threads: 1,
            ..WalkOptions::default()
        };
        let (mut out, mut errs, mut later) = (Vec::new(), Vec::new(), Vec::new());
        provider
            .read_dir_split(&handle, &opts, &mut out, &mut errs, &mut later)
            .unwrap();
        std::fs::rename(&dir, env.tmp_dir().join("moved")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        let names: Vec<NameRef> = out.iter().take(10).map(|e| e.name.clone()).collect();
        let mut batch = Vec::new();
        provider
            .stat_names(&handle, &names, &opts, &mut batch, &mut errs)
            .unwrap();
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(batch.len(), names.len());
    }

    #[test]
    fn p1_walk_02_kept_descriptors_stay_under_half_the_limit() {
        // A spine of 100 directories, each holding an empty one on either
        // side of the next: `a017`, `m017`, `z017`. One worker takes its
        // newest job first, so a level whose spine directory is not the
        // first listed keeps its descriptor for an empty directory left
        // until the spine below is read. The spine is listed between the
        // two in name order, creation order and its reverse, and in two of
        // three hash orders (each level's names differ), so most of the 100
        // levels keep one. Under a limit of 64 the walk keeps 32 and opens
        // the rest by path; it closes every one by its end.
        let env = TestEnv::new();
        let mut dir = env.tmp_dir().join("spine");
        let root = dir.clone();
        std::fs::create_dir(&dir).unwrap();
        for level in 0..100 {
            for side in ["a", "m", "z"] {
                std::fs::create_dir(dir.join(format!("{side}{level:03}"))).unwrap();
            }
            dir.push(format!("m{level:03}"));
        }
        // The child process: in this one, the tests running beside it keep
        // descriptors of their own.
        let child = "platform::posix::tests::p1_walk_02_keep_child_process";
        let out = env
            .command(std::env::current_exe().unwrap())
            .args(["--exact", child, "--ignored", "--test-threads", "1"])
            .env(KEEP_DIR, &root)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains("1 passed"),
            "the child did not run: {stdout}"
        );
    }

    #[test]
    #[ignore = "run in a child process by p1_walk_02_kept_descriptors_stay_under_half_the_limit"]
    fn p1_walk_02_keep_child_process() {
        let Some(root) = std::env::var_os(KEEP_DIR).map(PathBuf::from) else {
            return;
        };
        // The hard limit too, so the raise at the walk's start stays at 64.
        let limit = libc::rlimit {
            rlim_cur: 64,
            rlim_max: 64,
        };
        // SAFETY: `limit` is a valid rlimit that setrlimit only reads.
        assert_eq!(
            unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) },
            0
        );
        let opts = WalkOptions {
            threads: 1,
            ..WalkOptions::default()
        };
        let (entries, errors, unreadable) = walk_counts(&root, &opts);
        assert!(
            unreadable.is_empty(),
            "directories closed with {unreadable:?}"
        );
        assert_eq!(errors, 0);
        assert_eq!(entries, 1 + 100 * 3);
        assert_eq!(KEEP_LIMIT.load(Ordering::Relaxed), 32);
        assert_eq!(
            KEPT_PEAK.load(Ordering::Relaxed),
            32,
            "the most kept at once"
        );
        assert_eq!(KEPT.load(Ordering::Relaxed), 0, "kept after the walk");
    }

    #[test]
    fn p5_sec_03_read_regular_reads_to_its_cap_and_refuses_past_it() {
        let env = TestEnv::new();
        let file = env.tmp_dir().join("eight");
        std::fs::write(&file, b"12345678").unwrap();
        for follow in [true, false] {
            assert_eq!(read_regular(&file, 8, follow).unwrap(), b"12345678");
            let error = read_regular(&file, 7, follow).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        }
        // More than its length said (a file that grew after the check):
        // refused once past the cap, never truncated, the memory bounded.
        let endless = read_capped(io::repeat(0), 0, 1 << 20).unwrap_err();
        assert_eq!(endless.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(read_capped(&b"abc"[..], 0, 3).unwrap(), b"abc");
    }

    #[test]
    fn p5_sec_03_read_regular_refuses_what_is_not_a_regular_file_unopened() {
        use std::fs::OpenOptions;
        use std::os::unix::fs::OpenOptionsExt;
        use std::sync::mpsc;

        let env = TestEnv::new();
        let dir = env.tmp_dir();
        // A FIFO with a writer blocked opening it, which only a reader's
        // open would wake.
        let fifo = dir.join("fifo");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        let (tx, woke) = mpsc::channel();
        let writer = {
            let fifo = fifo.clone();
            thread::spawn(move || {
                let _open = OpenOptions::new().write(true).open(&fifo);
                let _ = tx.send(());
            })
        };
        thread::sleep(Duration::from_millis(100));
        std::os::unix::fs::symlink("/dev/zero", dir.join("zero")).unwrap();
        for (path, follow) in [
            (fifo.clone(), true),
            (fifo.clone(), false),
            (PathBuf::from("/dev/zero"), true),
            (dir.join("zero"), true),
        ] {
            let error = read_regular(&path, 1 << 20, follow).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::InvalidInput,
                "{} {follow}: {error}",
                path.display()
            );
        }
        assert!(
            woke.recv_timeout(Duration::from_millis(200)).is_err(),
            "the FIFO was opened"
        );
        let error = read_regular(&dir, 1 << 20, true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::IsADirectory);
        // Wakes the writer.
        let _read = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        writer.join().unwrap();
        assert!(woke.recv().is_ok(), "the writer did not wake");
    }

    #[test]
    fn p5_sec_03_read_regular_follows_a_final_link_only_when_asked() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        std::fs::write(dir.join("file"), b"text").unwrap();
        std::os::unix::fs::symlink("file", dir.join("link")).unwrap();
        std::os::unix::fs::symlink("gone", dir.join("dangling")).unwrap();
        assert_eq!(read_regular(&dir.join("link"), 4, true).unwrap(), b"text");
        for (name, follow) in [("link", false), ("dangling", false), ("dangling", true)] {
            let error = read_regular(&dir.join(name), 4, follow).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotFound, "{name} {follow}");
        }
    }

    #[test]
    fn p1_walk_02_names_pass_to_c_from_the_stack() {
        for len in [0, 1, 255, 256, 300] {
            let name = vec![b'n'; len];
            let back = with_c_name(&name, |c| Ok(c.to_bytes().to_vec())).unwrap();
            assert_eq!(back, name, "a name of {len} bytes");
        }
        let nul = with_c_name(b"a\0b", |_| Ok(()));
        assert_eq!(nul.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn p5_sec_07_a_checked_by_path_open_follows_no_link_on_the_way() {
        let env = TestEnv::new();
        let base = env.tmp_dir().canonicalize().unwrap();
        std::fs::create_dir_all(base.join("real/sub")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("via")).unwrap();
        let flag = super::no_link_flag();
        assert!(flag.is_some(), "this kernel honours the flag");
        super::open_no_link(&base.join("real/sub"), flag).unwrap();
        // macOS refuses a link in any component; Linux leaves it to the
        // device and inode check, which follows.
        #[cfg(target_os = "macos")]
        {
            let error = super::open_no_link(&base.join("via/sub"), flag).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::ELOOP), "{error}");
            // And so does a checked walk's open by path, before its inode check.
            let mut through = DirHandle::detached(base.join("via/sub"), 0);
            through.checked = true;
            let error = super::checked_by_path(&through).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::ELOOP), "{error}");
            assert!(super::super::macos::nofollow::refuses_link(c"/tmp"));
            // A directory, not a link, opens: what a kernel that ignores the
            // flag answers, refused as unsupported.
            let real =
                std::ffi::CString::new(base.join("real").into_os_string().into_encoded_bytes())
                    .unwrap();
            assert!(!super::super::macos::nofollow::refuses_link(&real));
        }
        // Without the flag nothing is opened.
        let error = super::open_no_link(&base.join("real/sub"), None).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOTSUP), "{error}");
    }

    #[test]
    fn p5_sec_07_a_checked_walk_past_its_kept_descriptors_reads_the_whole_tree() {
        // The spine of p1_walk_02_kept_descriptors_stay_under_half_the_limit,
        // walked from a held root under the same limit: the directories past
        // the 32 kept open by path, O_NOFOLLOW_ANY on macOS, and are read.
        let env = TestEnv::new();
        let mut dir = env.tmp_dir().canonicalize().unwrap().join("spine");
        let root = dir.clone();
        std::fs::create_dir(&dir).unwrap();
        for level in 0..100 {
            for side in ["a", "m", "z"] {
                std::fs::create_dir(dir.join(format!("{side}{level:03}"))).unwrap();
            }
            dir.push(format!("m{level:03}"));
        }
        let child = "platform::posix::tests::p5_sec_07_checked_keep_child_process";
        let out = env
            .command(std::env::current_exe().unwrap())
            .args(["--exact", child, "--ignored", "--test-threads", "1"])
            .env(KEEP_DIR, &root)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains("1 passed"),
            "the child did not run: {stdout}"
        );
    }

    #[test]
    #[ignore = "run in a child process by p5_sec_07_a_checked_walk_past_its_kept_descriptors_reads_the_whole_tree"]
    fn p5_sec_07_checked_keep_child_process() {
        let Some(root) = std::env::var_os(KEEP_DIR).map(PathBuf::from) else {
            return;
        };
        let limit = libc::rlimit {
            rlim_cur: 64,
            rlim_max: 64,
        };
        // SAFETY: `limit` is a valid rlimit that setrlimit only reads.
        assert_eq!(
            unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) },
            0
        );
        let parent = crate::CheckedDir::open(root.parent().unwrap()).unwrap();
        let held = parent.hold(root.file_name().unwrap()).unwrap();
        drop(parent);
        let opts = WalkOptions {
            threads: 1,
            held_root: Some(std::sync::Arc::new(held)),
            ..WalkOptions::default()
        };
        let (entries, errors, unreadable) = walk_counts(&root, &opts);
        assert!(
            unreadable.is_empty(),
            "directories closed with {unreadable:?}"
        );
        assert_eq!(errors, 0);
        assert_eq!(entries, 1 + 100 * 3);
        assert_eq!(KEEP_LIMIT.load(Ordering::Relaxed), 32);
        assert_eq!(
            KEPT_PEAK.load(Ordering::Relaxed),
            32,
            "the most kept at once"
        );
    }
}
