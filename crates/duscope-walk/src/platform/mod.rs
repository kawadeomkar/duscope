//! The platform providers. These modules hold the crate's only `unsafe`
//! code, and every block carries a `// SAFETY:` comment.

#![allow(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod fallback;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod posix;
mod reveal;

use std::sync::Once;

use crate::Provider;

#[cfg(target_os = "linux")]
pub(crate) use linux::held::{
    WalkMounts, answers_for, checked_mount_info, checked_volume, held_entry, held_volume,
    mount_changes,
};
#[cfg(target_os = "linux")]
pub(crate) use linux::ident::{automounter, automounts_below};
#[cfg(target_os = "macos")]
pub(crate) use macos::held::held_entry;
#[cfg(target_os = "macos")]
pub(crate) use macos::ident::{automounter, automounts_below};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::DirFd;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) use posix::ident_of_path;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::place::{link_no_replace, make_private, rename_no_replace, sync_file};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use posix::signal::{InterruptWatch, SaveWatch};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use posix::unlink::CheckedDir;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use posix::unlink::HeldRoot;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::unlink::sync_checked;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::unlink::{create_checked, remove_dir_checked, unlink_checked};

/// A walk's root held open through descriptors: none is held on this
/// platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[derive(Debug)]
pub enum HeldRoot {}

/// A walk armed for Ctrl-C: none is armed on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[derive(Debug)]
pub enum InterruptWatch {}

/// A save armed for SIGINT, SIGTERM and SIGHUP: none is armed on this
/// platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[derive(Debug)]
pub enum SaveWatch {}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl SaveWatch {
    /// Stands the save down: there is none.
    pub fn stand_down(self) -> Option<crate::Ending> {
        match self {}
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl HeldRoot {
    /// The root's path: there is none.
    pub fn path(&self) -> &std::path::Path {
        match *self {}
    }

    /// Whether the root is a directory: there is none.
    pub fn is_dir(&self) -> bool {
        match *self {}
    }

    /// Whether the root's volume is read-only: there is none.
    ///
    /// # Errors
    ///
    /// Never: no root is held on this platform.
    pub fn read_only(&self) -> std::io::Result<bool> {
        match *self {}
    }

    /// The root's descriptor: there is none.
    pub(crate) fn dir_fd(&self) -> Option<std::sync::Arc<DirFd>> {
        match *self {}
    }
}

/// What one checked walk keeps of the mount table: nothing but on Linux,
/// where its reads of volumes share the table.
#[cfg(not(target_os = "linux"))]
#[derive(Debug, Default)]
pub(crate) struct WalkMounts {}

/// A number that stays the same while the mount id `mnt_id` cannot have gone
/// to another mount: what a walk read of an id stands to its end but on
/// Linux.
#[cfg(not(target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)] // `None` where Linux cannot say
pub(crate) fn mount_changes(_mounts: &WalkMounts, _mnt_id: u64) -> Option<u64> {
    Some(0)
}

/// Whether `read`, what was read of the mount `entry` is on at `path`,
/// answers for the entry's mount id: whatever was read does but on Linux.
#[cfg(not(target_os = "linux"))]
pub(crate) fn answers_for(
    _read: Option<&crate::VolumeInfo>,
    _entry: &crate::Entry,
    _path: &std::path::Path,
) -> bool {
    true
}

/// The volume of a held walk root ([`macos::held::held_volume`]).
#[cfg(target_os = "macos")]
pub(crate) fn held_volume(
    _mounts: &WalkMounts,
    held: &HeldRoot,
) -> std::io::Result<crate::VolumeInfo> {
    macos::held::held_volume(held)
}

/// The volume of a directory a checked walk enters
/// ([`macos::held::checked_volume`]).
#[cfg(target_os = "macos")]
pub(crate) fn checked_volume(
    _mounts: &WalkMounts,
    dir: &crate::DirHandle,
    entry: &crate::Entry,
    target: Option<&std::path::Path>,
    automount: bool,
) -> std::io::Result<crate::VolumeInfo> {
    macos::held::checked_volume(dir, entry, target, automount)
}

/// The volume mounted at a directory a checked walk meets
/// ([`macos::held::checked_mount_info`]).
#[cfg(target_os = "macos")]
pub(crate) fn checked_mount_info(
    _mounts: &WalkMounts,
    dir: &crate::DirHandle,
    entry: &crate::Entry,
) -> std::io::Result<crate::VolumeInfo> {
    macos::held::checked_mount_info(dir, entry)
}

/// The entry of a held walk root: none is held on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn held_entry(
    held: &HeldRoot,
    _opts: &crate::WalkOptions,
) -> std::io::Result<crate::Entry> {
    match *held {}
}

/// The volume of a held walk root: none is held on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn held_volume(
    _mounts: &WalkMounts,
    held: &HeldRoot,
) -> std::io::Result<crate::VolumeInfo> {
    match *held {}
}

/// The volume of a directory a checked walk enters: there is no checked
/// walk on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn checked_volume(
    _mounts: &WalkMounts,
    _dir: &crate::DirHandle,
    _entry: &crate::Entry,
    _target: Option<&std::path::Path>,
    _automount: bool,
) -> std::io::Result<crate::VolumeInfo> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Where an automounter mounts a filesystem on a directory when the walk
/// opens it, with no mark on its entry: nowhere on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn automounts_below(_dir: &crate::DirHandle) -> Option<crate::VolumeClass> {
    None
}

/// Whether a mount the walk crossed into is an automounter's: none on this
/// platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn automounter(_mount: &crate::VolumeInfo) -> bool {
    false
}

/// The volume mounted at a directory a checked walk meets: there is no
/// checked walk on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn checked_mount_info(
    _mounts: &WalkMounts,
    _dir: &crate::DirHandle,
    _entry: &crate::Entry,
) -> std::io::Result<crate::VolumeInfo> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// A directory's open descriptor: none is opened on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[derive(Debug)]
pub(crate) enum DirFd {}

/// Sets the process up for walking, once, whichever provider is built
/// first: the descriptor limit is raised and the descriptor table grown, and
/// on macOS dataless files are never downloaded.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn setup() {
    static SETUP: Once = Once::new();
    SETUP.call_once(|| {
        posix::raise_nofile_limit();
        #[cfg(target_os = "macos")]
        macos::keep_dataless_files();
    });
}

/// The soft descriptor limit, raised as a walk raises it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn descriptor_limit() -> Option<usize> {
    posix::descriptor_limit()
}

/// The soft descriptor limit: not read on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn descriptor_limit() -> Option<usize> {
    None
}

/// Sets the process up for walking: nothing to do on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn setup() {}

/// This platform's provider.
#[cfg(target_os = "macos")]
#[allow(clippy::unnecessary_wraps)] // `None` where no provider is built
pub(crate) fn native() -> Option<Box<dyn Provider>> {
    Some(Box::new(macos::MacProvider::new()))
}

/// This platform's provider.
#[cfg(target_os = "linux")]
#[allow(clippy::unnecessary_wraps)] // `None` where no provider is built
pub(crate) fn native() -> Option<Box<dyn Provider>> {
    Some(Box::new(linux::LinuxProvider::new()))
}

/// This platform's provider: none is built here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn native() -> Option<Box<dyn Provider>> {
    None
}

/// The fallback provider, `readdir` and `fstatat`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::unnecessary_wraps)] // `None` where no provider is built
pub(crate) fn fallback() -> Option<Box<dyn Provider>> {
    setup();
    #[cfg(target_os = "linux")]
    linux::ident::new_scan();
    Some(Box::new(fallback::FallbackProvider::default()))
}

/// Makes SIGINT set `flag`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn cancel_on_interrupt(
    flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<bool> {
    posix::signal::cancel_on_interrupt(flag)
}

/// Arms Ctrl-C for a walk, through the process's one watcher.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn watch_interrupt(
    flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    action: fn(),
) -> std::io::Result<Option<InterruptWatch>> {
    posix::signal::watch(flag, action)
}

/// Arms SIGINT, SIGTERM and SIGHUP for a save, through the process's one
/// watcher.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn watch_save(
    flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<Option<SaveWatch>> {
    posix::signal::watch_save(flag)
}

/// Ends the process by `ending`'s signal, its default action put back.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn end_by(ending: crate::Ending) -> ! {
    posix::signal::end_by(ending)
}

/// Whether the directory at `dir` holds a valid `CACHEDIR.TAG`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn cachedir_tag(dir: &std::path::Path) -> bool {
    posix::cachedir_tag(dir)
}

/// Whether the directory at `dir` holds a valid `CACHEDIR.TAG`: not read on
/// this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn cachedir_tag(_dir: &std::path::Path) -> bool {
    false
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::output::{nobody_reads, open_to_write_no_wait, write_waiting};

/// `path` opened to be written, neither made nor emptied: an open that may
/// wait, on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn open_to_write_no_wait(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).open(path)
}

/// Whether `e` says a FIFO nobody reads: never, as the open waits here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn nobody_reads(_e: &std::io::Error) -> bool {
    false
}

/// Whether the character device numbered `rdev` is one of `/dev/rdiskN`,
/// names only the kernel or root makes: an lstat of each, so no disk is
/// opened. A block device's number says nothing: one that is no disk can
/// have a terminal's (an APFS image's `/dev/apfs-raw-device.2.0` has that of
/// `/dev/tty`).
#[cfg(target_os = "macos")]
pub(crate) fn raw_disk(rdev: u64) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    for entry in std::fs::read_dir("/dev")? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b"rdisk")
            && std::fs::symlink_metadata(entry.path()).is_ok_and(|at| at.rdev() == rdev)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the character device numbered `rdev` is a raw disk, by its
/// major ([`linux::raw_disk`]): nothing is listed or opened.
#[cfg(target_os = "linux")]
#[allow(clippy::unnecessary_wraps)] // an error where the platform lists `/dev`
pub(crate) fn raw_disk(rdev: u64) -> std::io::Result<bool> {
    Ok(linux::raw_disk(rdev))
}

/// Whether the character device numbered `rdev` is a raw disk: none is
/// known on this platform, for which no rule is built.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[allow(clippy::unnecessary_wraps)] // an error where the platform lists `/dev`
pub(crate) fn raw_disk(_rdev: u64) -> std::io::Result<bool> {
    Ok(false)
}

/// Writes `buf` through `file`: a plain write, as the open waits here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn write_waiting(mut file: &std::fs::File, buf: &[u8]) -> std::io::Result<usize> {
    std::io::Write::write(&mut file, buf)
}

/// The regular file at `path`, at most `cap` bytes.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn read_regular(
    path: &std::path::Path,
    cap: u64,
    follow: bool,
) -> std::io::Result<Vec<u8>> {
    posix::read_regular(path, cap, follow)
}

/// The regular file at `path`: not read on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn read_regular(
    _path: &std::path::Path,
    _cap: u64,
    _follow: bool,
) -> std::io::Result<Vec<u8>> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Blocks until SIGINT arrives (`true`) or [`stand_down_interrupt`] is
/// called (`false`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn wait_for_interrupt() -> bool {
    posix::signal::wait_for_interrupt()
}

/// Wakes the thread waiting for SIGINT; the handler stays.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn stand_down_interrupt() {
    posix::signal::stand_down();
}

/// Gives SIGINT back the action the handler replaced.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn restore_interrupt() -> std::io::Result<()> {
    posix::signal::restore()
}

/// Blocks until SIGINT arrives: never here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn wait_for_interrupt() -> bool {
    false
}

/// Wakes the thread waiting for SIGINT: none here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn stand_down_interrupt() {}

/// Gives SIGINT back the action the handler replaced: none is installed
/// here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[allow(clippy::unnecessary_wraps)] // an error where the platform installs one
pub(crate) fn restore_interrupt() -> std::io::Result<()> {
    Ok(())
}

/// The size of the terminal on stdout.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn terminal_size() -> Option<(u16, u16)> {
    posix::winsize::terminal_size()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::typeahead::{discard_terminal_input, terminal_line_within};

/// Discards what a terminal received before now: not known how here, so a
/// question is never answered by it.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn discard_terminal_input(_: std::os::fd::BorrowedFd<'_>) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Whether a terminal has a line to read: not known how here either.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn terminal_line_within(
    _: std::os::fd::BorrowedFd<'_>,
    _: std::time::Duration,
) -> std::io::Result<bool> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// The operating system and its kernel release.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn system() -> String {
    posix::system::system()
}

/// The operating system: its name alone on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn system() -> String {
    std::env::consts::OS.to_owned()
}

/// The effective user id.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn effective_uid() -> u32 {
    posix::system::effective_uid()
}

/// The effective user id: none on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn effective_uid() -> u32 {
    0
}

/// Whether the process `pid` is running.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn process_alive(pid: u32) -> bool {
    posix::system::process_alive(pid)
}

/// Whether the process `pid` is running: taken to be, on this platform, so
/// only an age decides.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn process_alive(_pid: u32) -> bool {
    true
}

/// The command lines that show `path` in the file manager, to be tried in
/// order: Finder's reveal on macOS; elsewhere the freedesktop file manager
/// interface, alone ([`reveal`]). Both are compiled on every platform;
/// `cfg!` picks this one's.
pub(crate) fn reveal_commands(path: &std::path::Path) -> Vec<Vec<std::ffi::OsString>> {
    if cfg!(target_os = "macos") {
        reveal::finder(path)
    } else {
        reveal::freedesktop(path)
    }
}

/// The user's cache directory under `home` when `XDG_CACHE_HOME` is unset:
/// macOS's `~/Library/Caches`.
#[cfg(target_os = "macos")]
pub(crate) fn cache_dir(home: &std::path::Path) -> std::path::PathBuf {
    home.join("Library").join("Caches")
}

/// The user's cache directory under `home` when `XDG_CACHE_HOME` is unset:
/// the XDG default, `~/.cache`.
#[cfg(not(target_os = "macos"))]
pub(crate) fn cache_dir(home: &std::path::Path) -> std::path::PathBuf {
    home.join(".cache")
}

/// Whether the Trash takes only items it can move into a Trash of a test's
/// own. A debug build, a test's or one run by hand, guards it with nothing
/// asked, so that a test calling the library in its own process, whose
/// environment no test sets, is guarded as well as a command a test runs;
/// `DUSCOPE_TEST_TRASH=allow` lifts the guard, and any other value keeps it.
/// On Linux the Trash under `$XDG_DATA_HOME` counts as a test's own, whoever
/// set it. A release build has no guard, and does not read the variable.
fn trash_guarded() -> bool {
    cfg!(debug_assertions)
        && std::env::var_os("DUSCOPE_TEST_TRASH").is_none_or(|value| value != "allow")
}

/// Moves `path` to the Trash when its device and inode are `expect`.
#[cfg(target_os = "macos")]
pub(crate) fn trash(path: &std::path::Path, expect: (u64, u64)) -> Result<(), crate::TrashError> {
    macos::trash::trash(path, expect, trash_guarded())
}

/// Moves `path` to the Trash when its device and inode are `expect`.
#[cfg(target_os = "linux")]
pub(crate) fn trash(path: &std::path::Path, expect: (u64, u64)) -> Result<(), crate::TrashError> {
    linux::trash::trash(path, expect, trash_guarded())
}

/// Moves `path` to the Trash: there is none on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn trash(_path: &std::path::Path, _expect: (u64, u64)) -> Result<(), crate::TrashError> {
    let _ = trash_guarded();
    Err(crate::TrashError::Unavailable(
        "duscope has no Trash on this platform".to_owned(),
    ))
}

/// Whether `path` is a firmlink.
#[cfg(target_os = "macos")]
pub(crate) fn firmlink(path: &std::path::Path) -> bool {
    macos::trash::firmlink(path)
}

/// Whether `path` is a firmlink: there are none on this platform.
#[cfg(not(target_os = "macos"))]
pub(crate) fn firmlink(_path: &std::path::Path) -> bool {
    false
}

/// The stamp of each directory at `dirs`, in order.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn stamp_dirs<'a>(
    dirs: impl Iterator<Item = &'a std::path::Path>,
    follow_symlinks: bool,
) -> Vec<std::io::Result<crate::DirStamp>> {
    posix::stamp::stamp_dirs(dirs, follow_symlinks)
}

/// The stamp of each directory at `dirs`: none is read on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn stamp_dirs<'a>(
    dirs: impl Iterator<Item = &'a std::path::Path>,
    _follow_symlinks: bool,
) -> Vec<std::io::Result<crate::DirStamp>> {
    dirs.map(|_| Err(std::io::ErrorKind::Unsupported.into()))
        .collect()
}

/// The bytes of data `file` holds, counted to `enough`
/// ([`posix::data::data_bytes`]).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::data::data_bytes;

/// The bytes of data `file` holds: not known on this platform, an error
/// that a saved scan's reader takes as the pages the file claims.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn data_bytes(_file: &std::fs::File, _enough: u64) -> std::io::Result<u64> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// The regular file at `path`, opened to read without waiting
/// ([`posix::data::open_regular`]).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::data::open_regular;

/// The regular file at `path`, opened to read: a plain open on this
/// platform, its type checked through the descriptor.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn open_regular(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let file = std::fs::File::open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

/// The directory at `path`, opened to read ([`posix::open_dir`]).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn open_directory(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    posix::open_dir(path).map(std::fs::File::from)
}

/// The directory at `path`, opened to read: none is opened on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn open_directory(_path: &std::path::Path) -> std::io::Result<std::fs::File> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// A name that opens `file` itself ([`posix::data::descriptor_path`]).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::data::descriptor_path;

/// A name that opens `file` itself: none on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn descriptor_path(
    _file: &std::fs::File,
) -> std::io::Result<Option<std::path::PathBuf>> {
    Ok(None)
}

/// The most memory the process has held resident at once
/// ([`posix::data::peak_resident`]).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use posix::data::peak_resident;

/// The most memory the process has held resident at once: unknown on this
/// platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn peak_resident() -> Option<u64> {
    None
}

/// Whether the volume holding `path` is mounted read-only.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn read_only(path: &std::path::Path) -> std::io::Result<bool> {
    posix::read_only(path)
}

/// Whether the volume holding `path` is mounted read-only: not known on this
/// platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn read_only(_path: &std::path::Path) -> std::io::Result<bool> {
    Ok(false)
}

/// Whether the entry at `path`, read as `meta`, is a mount point: on Linux
/// the root of a mount where the system tells one (see
/// [`linux::mount_point`]).
#[cfg(target_os = "linux")]
pub(crate) fn mount_point(path: &std::path::Path, meta: &std::fs::Metadata) -> bool {
    linux::mount_point(path, meta)
}

/// Whether the entry at `path`, read as `meta`, is a mount point: when its
/// device is not its directory's. On macOS every mount has a device of its
/// own (its `f_fsid`, which its entries' `st_dev` reports) and there are no
/// bind mounts.
#[cfg(not(target_os = "linux"))]
pub(crate) fn mount_point(path: &std::path::Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    path.parent()
        .is_some_and(|parent| other_device(parent, meta.dev()))
}

/// Whether `name` in `dir`, read there as `stat`, is a mount point, read
/// through `dir`'s descriptor (see [`linux::checked_mount_point`]).
#[cfg(target_os = "linux")]
pub(crate) fn checked_mount_point(
    dir: &CheckedDir,
    name: &std::ffi::OsStr,
    stat: &crate::EntryStat,
) -> bool {
    linux::checked_mount_point(dir, name, stat)
}

/// Whether `name` in `dir`, read there as `stat`, is a mount point: when
/// its device is not the directory's, read through its descriptor, as
/// [`mount_point`] tells one here.
#[cfg(target_os = "macos")]
pub(crate) fn checked_mount_point(
    dir: &CheckedDir,
    _name: &std::ffi::OsStr,
    stat: &crate::EntryStat,
) -> bool {
    stat.dev != dir.dev()
}

/// How many hard links the folder open on `fd` has; `None` where its volume
/// does not say. On macOS a folder of an HFS+ volume may have several.
#[cfg(target_os = "macos")]
pub(crate) fn folder_links(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<Option<u32>> {
    macos::ident::folder_links(fd)
}

/// How many hard links the folder open on `fd` has: one, since no other
/// system links a folder twice.
#[cfg(not(target_os = "macos"))]
#[allow(clippy::unnecessary_wraps)] // macOS's is `None` where not known
pub(crate) fn folder_links(_fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<Option<u32>> {
    Ok(Some(1))
}

/// Whether the directory `dir` is on another device than `dev`; false where
/// it cannot be read.
pub(crate) fn other_device(dir: &std::path::Path, dev: u64) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(dir).is_ok_and(|meta| meta.dev() != dev)
}

/// The mount point nearest `dir` at it or under it, in the mount table read
/// now.
#[cfg(target_os = "linux")]
pub(crate) fn mount_point_under(
    dir: &std::path::Path,
) -> std::io::Result<Option<std::path::PathBuf>> {
    linux::mount_point_under(dir)
}

/// The mount point nearest `dir` at it or under it, in the kernel's record
/// of its mounts read now, `dir` in each of its paths.
#[cfg(target_os = "macos")]
pub(crate) fn mount_point_under(
    dir: &std::path::Path,
) -> std::io::Result<Option<std::path::PathBuf>> {
    macos::mount_point_under(dir)
}

/// The path the system gives now for the directory open on `fd`.
#[cfg(target_os = "linux")]
pub(crate) fn fd_path(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<std::path::PathBuf> {
    linux::fd_path(fd)
}

/// The path the system gives now for the directory open on `fd`.
#[cfg(target_os = "macos")]
pub(crate) fn fd_path(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<std::path::PathBuf> {
    macos::fd_path(fd)
}

/// Whether a test run asked that the Full Disk Access probe meet the
/// refusal of macOS's privacy protections on both its folders
/// (`DUSCOPE_TEST_TCC=denied`, honoured in debug builds only, as
/// `DUSCOPE_TEST_NOW` is).
fn tcc_denied() -> bool {
    cfg!(debug_assertions) && std::env::var_os("DUSCOPE_TEST_TCC").is_some_and(|v| v == "denied")
}

/// The folders of a home that macOS's privacy protections (TCC) refuse to
/// a process without Full Disk Access, which the probe opens: a heuristic,
/// since Full Disk Access has no API.
pub(crate) const TCC_PROBES: [&str; 2] = ["Library/Mail", "Library/Safari"];

/// The folders of `home` the privacy protections keep from a process
/// without Full Disk Access ([`TCC_PROBES`]) that lie below `root`, each
/// relative to it, by any path the system gives it ([`below`]): on macOS,
/// and elsewhere only where a test run asked for the refusal
/// ([`tcc_denied`]).
pub(crate) fn privacy_protected_below(
    root: &std::path::Path,
    home: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    if cfg!(target_os = "macos") || tcc_denied() {
        TCC_PROBES
            .iter()
            .flat_map(|rel| below(root, &home.join(rel)))
            .collect()
    } else {
        Vec::new()
    }
}

/// `path` relative to `root`, both absolute and resolved, by each path the
/// system gives it that lies at or below `root`: on macOS a directory of
/// the Data volume has two.
#[cfg(target_os = "macos")]
fn below(root: &std::path::Path, path: &std::path::Path) -> Vec<std::path::PathBuf> {
    macos::below(root, path)
}

/// `path` relative to `root`, both absolute and resolved, where it lies at
/// or below `root`: a directory has one path on this platform.
#[cfg(not(target_os = "macos"))]
fn below(root: &std::path::Path, path: &std::path::Path) -> Vec<std::path::PathBuf> {
    path.strip_prefix(root)
        .map(std::path::Path::to_path_buf)
        .into_iter()
        .collect()
}

/// Whether this process lacks Full Disk Access, by the probe of `home`.
#[cfg(target_os = "macos")]
pub(crate) fn full_disk_access_missing(home: &std::path::Path) -> bool {
    macos::full_disk_access_missing(home, tcc_denied())
}

/// Whether this process lacks Full Disk Access: there is no such grant on
/// this platform, so only a test's `DUSCOPE_TEST_TCC` says so.
#[cfg(not(target_os = "macos"))]
pub(crate) fn full_disk_access_missing(_home: &std::path::Path) -> bool {
    tcc_denied()
}

/// Whether a walk of `root` under `opts` reaches `path`.
#[cfg(target_os = "macos")]
pub(crate) fn reaches(
    root: &std::path::Path,
    path: &std::path::Path,
    opts: &crate::WalkOptions,
) -> bool {
    macos::reaches(root, path, opts)
}

/// Whether a walk of `root` reaches `path`: a directory has one path on
/// this platform, so `path` is `root` or lies below it.
#[cfg(not(target_os = "macos"))]
pub(crate) fn reaches(
    root: &std::path::Path,
    path: &std::path::Path,
    _opts: &crate::WalkOptions,
) -> bool {
    path.starts_with(root)
}

/// The mount id `-x` keeps a walk of `root` on beside the root's own
/// ([`Provider::joined_volume`](crate::Provider::joined_volume)), by this
/// system's layout.
#[cfg(target_os = "macos")]
pub(crate) fn joined_volume(root: &std::path::Path) -> Option<u64> {
    macos::joined_volume(root)
}

/// The mount id `-x` keeps a walk of `root` on beside the root's own: none
/// on this platform, where `-x` keeps to the root's mount alone.
#[cfg(not(target_os = "macos"))]
pub(crate) fn joined_volume(_root: &std::path::Path) -> Option<u64> {
    None
}

/// Whether a walk rooted at `folder` goes differently under it than a walk
/// of `root` does.
#[cfg(target_os = "macos")]
pub(crate) fn walk_differs_below(
    root: &std::path::Path,
    folder: &std::path::Path,
    opts: &crate::WalkOptions,
) -> bool {
    macos::walk_differs_below(root, folder, opts)
}

/// Whether a walk rooted at `folder` goes differently under it than a walk
/// of `root` does by a rule for the Data volume: there is none here. (A bind
/// cycle does rest on where a walk starts; the caller asks the saved scan.)
#[cfg(not(target_os = "macos"))]
pub(crate) fn walk_differs_below(
    _root: &std::path::Path,
    _folder: &std::path::Path,
    _opts: &crate::WalkOptions,
) -> bool {
    false
}

/// The app a Full Disk Access grant for this process belongs to.
#[cfg(target_os = "macos")]
pub(crate) fn host_app() -> Option<String> {
    macos::host_app()
}

/// The app a Full Disk Access grant for this process belongs to: there are
/// no such grants on this platform.
#[cfg(not(target_os = "macos"))]
pub(crate) fn host_app() -> Option<String> {
    None
}

/// The extents of the file at `path`, through `FIEMAP`.
#[cfg(target_os = "linux")]
pub(crate) fn extents(path: &std::path::Path) -> std::io::Result<Option<crate::Extents>> {
    linux::fiemap::extents(path).map(Some)
}

/// The extents of the file at `path`: no extent map is read on this
/// platform.
#[cfg(not(target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)] // `Some` where the platform reads one
pub(crate) fn extents(_path: &std::path::Path) -> std::io::Result<Option<crate::Extents>> {
    Ok(None)
}

/// The size of the terminal on stdout: unknown on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn terminal_size() -> Option<(u16, u16)> {
    None
}

/// Makes SIGINT set `flag`: not on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn cancel_on_interrupt(
    _flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<bool> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Arms Ctrl-C for a walk: not on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn watch_interrupt(
    _flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    _action: fn(),
) -> std::io::Result<Option<InterruptWatch>> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Arms a save for the signals that end a process: not on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn watch_save(
    _flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<Option<SaveWatch>> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Ends the process with the status `ending`'s signal gives: by exiting
/// with 128 plus its number on this platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn end_by(ending: crate::Ending) -> ! {
    let number = match ending {
        crate::Ending::Interrupt => 2,
        crate::Ending::Terminate => 15,
        crate::Ending::HangUp => 1,
    };
    std::process::exit(128 + number)
}

/// The fallback provider: none is built here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn fallback() -> Option<Box<dyn Provider>> {
    None
}

/// The system's latest `FSEvents` event id.
#[cfg(target_os = "macos")]
pub(crate) fn fsevents_now() -> Option<u64> {
    macos::fsevents::current_event_id()
}

/// The system's latest `FSEvents` event id: there is none on this platform.
#[cfg(not(target_os = "macos"))]
pub(crate) fn fsevents_now() -> Option<u64> {
    None
}

/// The UUID of the `FSEvents` database of the volume on `dev`.
#[cfg(target_os = "macos")]
pub(crate) fn fsevents_uuid(dev: u64) -> Option<String> {
    macos::fsevents::volume_uuid(dev)
}

/// The UUID of a volume's `FSEvents` database: there is none on this
/// platform.
#[cfg(not(target_os = "macos"))]
pub(crate) fn fsevents_uuid(_dev: u64) -> Option<String> {
    None
}

/// The `FSEvents` mark of the volume on `dev` at the event id `now`.
#[cfg(target_os = "macos")]
pub(crate) fn fsevents_mark(dev: u64, now: u64) -> Option<crate::FsEventsMark> {
    macos::fsevents::mark(dev, now)
}

/// A volume's `FSEvents` mark: there is none on this platform.
#[cfg(not(target_os = "macos"))]
pub(crate) fn fsevents_mark(_dev: u64, _now: u64) -> Option<crate::FsEventsMark> {
    None
}

/// The `FSEvents` history of the volume on `dev` below `under`, from
/// `mark`.
#[cfg(target_os = "macos")]
pub(crate) fn fsevents_replay(
    dev: u64,
    mark: &crate::FsEventsMark,
    under: &std::path::Path,
    timeout: std::time::Duration,
) -> Result<crate::fsevents::Replay, crate::FsEventsError> {
    macos::fsevents::replay(dev, mark, under, timeout)
}

/// The status-change times of `dir` and the directories above it on its
/// volume, as `FSEvents` spells their paths.
#[cfg(target_os = "macos")]
pub(crate) fn fsevents_path_ctimes(dir: &std::path::Path) -> Option<Vec<i64>> {
    macos::fsevents::path_ctimes(dir)
}

/// The times a volume's `FSEvents` history is checked with: none on this
/// platform, which keeps no history.
#[cfg(not(target_os = "macos"))]
pub(crate) fn fsevents_path_ctimes(_dir: &std::path::Path) -> Option<Vec<i64>> {
    None
}

/// A volume's `FSEvents` history: there is none on this platform.
#[cfg(not(target_os = "macos"))]
pub(crate) fn fsevents_replay(
    _dev: u64,
    _mark: &crate::FsEventsMark,
    _under: &std::path::Path,
    _timeout: std::time::Duration,
) -> Result<crate::fsevents::Replay, crate::FsEventsError> {
    Err(crate::FsEventsError::Unsupported)
}

/// A directory opened to remove entries from: none is opened on this
/// platform.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[derive(Debug)]
pub struct CheckedDir {
    never: std::convert::Infallible,
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl CheckedDir {
    /// Opens the directory `path`: not on this platform.
    ///
    /// # Errors
    ///
    /// Always, `Unsupported`.
    pub fn open(path: &std::path::Path) -> Result<CheckedDir, crate::RemoveError> {
        Err(crate::RemoveError::Io {
            path: path.to_owned(),
            source: std::io::ErrorKind::Unsupported.into(),
        })
    }

    /// The directory's path.
    pub fn path(&self) -> &std::path::Path {
        match self.never {}
    }

    /// An entry in the directory: there is none here.
    ///
    /// # Errors
    ///
    /// Never: no directory is opened on this platform.
    pub fn stat(&self, _name: &std::ffi::OsStr) -> std::io::Result<crate::EntryStat> {
        match self.never {}
    }

    /// A file in the directory: there is none here.
    ///
    /// # Errors
    ///
    /// Never: no directory is opened on this platform.
    pub fn read(&self, _name: &std::ffi::OsStr, _cap: u64) -> std::io::Result<Vec<u8>> {
        match self.never {}
    }

    /// Whether the directory holds a `CACHEDIR.TAG`: there is none here.
    pub fn cachedir_tag(&self) -> bool {
        match self.never {}
    }

    /// Whether an entry is a mount point: there is none here.
    pub fn mount_point(&self, _name: &std::ffi::OsStr, _stat: &crate::EntryStat) -> bool {
        match self.never {}
    }

    /// Whether the directory's volume is read-only: there is none here.
    ///
    /// # Errors
    ///
    /// Never: no directory is opened on this platform.
    pub fn read_only(&self) -> std::io::Result<bool> {
        match self.never {}
    }
}

/// Removes an entry: there is no directory to remove it from here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn unlink_checked(
    parent: &CheckedDir,
    _name: &std::ffi::OsStr,
    _expect: (u64, u64),
    _freed: &mut u64,
) -> Result<(), crate::RemoveError> {
    match parent.never {}
}

/// Creates a file: there is no directory to create it in here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn create_checked(
    parent: &CheckedDir,
    _name: &std::ffi::OsStr,
) -> std::io::Result<std::fs::File> {
    match parent.never {}
}

/// Syncs a directory: there is none to sync here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn sync_checked(dir: &CheckedDir) -> std::io::Result<()> {
    match dir.never {}
}

/// Renames a file: there is no directory to rename it in here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn rename_no_replace(
    dir: &CheckedDir,
    _from: &std::ffi::OsStr,
    _to: &std::ffi::OsStr,
) -> std::io::Result<()> {
    match dir.never {}
}

/// Links a file: there is no directory to link it in here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn link_no_replace(
    dir: &CheckedDir,
    _from: &std::ffi::OsStr,
    _to: &std::ffi::OsStr,
) -> std::io::Result<()> {
    match dir.never {}
}

/// Syncs a file as `std` does.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn sync_file(file: &std::fs::File) -> std::io::Result<()> {
    file.sync_all()
}

/// Sets a mode without following a link: there are no modes here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn make_private(_path: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Removes a directory: there is no directory to remove it from here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn remove_dir_checked(
    parent: &CheckedDir,
    _name: &std::ffi::OsStr,
    _expect: (u64, u64),
    _freed: &mut u64,
) -> Result<(), crate::RemoveError> {
    match parent.never {}
}

#[cfg(test)]
mod tests {
    use duscope_testkit::TestEnv;

    use super::trash_guarded;

    /// What decides whether the Trash is guarded, in processes of their own
    /// with each setting of `DUSCOPE_TEST_TRASH`: nothing is moved.
    #[test]
    fn p5_repo_02b_a_debug_build_guards_the_trash_unless_allow_lifts_it() {
        let env = TestEnv::new();
        for (setting, guarded) in [
            (None, true),
            (Some(""), true),
            (Some("guard"), true),
            (Some("Allow"), true),
            (Some("allow"), false),
        ] {
            let mut child = env.command(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "platform::tests::p5_repo_02b_child_says_whether_the_trash_is_guarded",
                ])
                .args(["--ignored", "--nocapture"])
                .env_remove("DUSCOPE_TEST_TRASH");
            if let Some(setting) = setting {
                child.env("DUSCOPE_TEST_TRASH", setting);
            }
            let out = child.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            // A release build has no guard, whatever the variable says.
            let guarded = guarded && cfg!(debug_assertions);
            assert!(
                stderr
                    .lines()
                    .any(|line| line == format!("guarded: {guarded}")),
                "{setting:?}: {stderr}"
            );
        }
    }

    #[test]
    #[ignore = "run in a child process by p5_repo_02b_a_debug_build_guards_the_trash_unless_allow_lifts_it"]
    fn p5_repo_02b_child_says_whether_the_trash_is_guarded() {
        eprintln!("guarded: {}", trash_guarded());
    }
}
