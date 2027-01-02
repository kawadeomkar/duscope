//! The `-o` file, which every verb's result reaches through [`write()`]:
//! whole or not at all, and never through a link planted at its name.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use crate::verbs::{Exit, Failure, WriteTo, write_hint};

/// The longest name a folder holds, in bytes: `NAME_MAX` on Linux. macOS's
/// APFS counts 255 UTF-16 units, which a name of 255 bytes never exceeds, so
/// a name cut to 255 bytes fits both.
const NAME_MAX: usize = 255;

/// How many temporary names a write tries, each with new random digits,
/// before a name that is taken fails it.
const TRIES: u32 = 8;

/// The first and the longest pause before the open of a FIFO nobody reads
/// yet is tried again ([`opened`]): it doubles from one to the other.
const FIRST_PAUSE: Duration = Duration::from_millis(2);
const LONGEST_PAUSE: Duration = Duration::from_millis(100);

/// The open of `-o`'s name of one of the process's own descriptors, made
/// when duscope started ([`hold_descriptor`]): that name, and the open or
/// its failure.
static HELD: OnceLock<(PathBuf, Result<File, Failure>)> = OnceLock::new();

/// Opens `path`, `-o`'s FILE, when it names one of the process's own
/// descriptors ([`names_a_descriptor`]): once, to append, neither made nor
/// emptied, before duscope opens anything of its own, and holds that open
/// for [`write()`]. So the name reaches only a descriptor the process was
/// started with (a shell's `3> file`), never one duscope opened since, such
/// as a saved scan's index, which Linux would open again to be written. A
/// descriptor that was not open fails the write as it fails here. Any other
/// `path` is [`write()`]'s alone.
pub(crate) fn hold_descriptor(path: &Path) {
    if names_a_descriptor(path) {
        // O_APPEND, neither O_CREAT nor O_TRUNC.
        let opened = OpenOptions::new().append(true).open(path);
        let _ = HELD.set((path.to_owned(), opened.map_err(|e| failed(path, &e))));
    }
}

/// Writes what `write` writes to the `-o` file `path`.
///
/// A name the kernel gives one of this process's own descriptors
/// ([`names_a_descriptor`]: `/dev/stdout`, `/dev/fd/3`) is written through
/// the open [`hold_descriptor`] made when duscope started, whatever it
/// reached: a shell's `> file` or `>> file` gets the output where the
/// shell's redirection means. Only the kernel or root makes a name there, so
/// no link planted there is followed, and no name is made beside it.
///
/// Any other `path` is opened to be written, neither made nor emptied, and
/// without waiting ([`opened`]), and what the open reached is read from its
/// descriptor, never from the path again:
/// - a block device or a raw disk; a character device that `path` reaches in
///   a shared folder ([`shared`]) but is not itself; and a FIFO or a regular
///   file of another user's that a symbolic link at `path` leads to, or that
///   `path` names in a shared folder (a regular file of the folder owner's
///   excepted), are refused ([`allowed`]);
/// - something other than a regular file (a FIFO, a terminal or another
///   device, stdout on a pipe) is written through that descriptor as the
///   bytes come, so what is written is what was looked at;
/// - a regular file, whose descriptor is closed unwritten, and nothing (a
///   symbolic link to nothing included) are replaced ([`replace_with`]), so
///   a symbolic or a hard link at `path` is replaced and what it led to is
///   left as it was. The new file has the bits of the user's own file, past
///   the umask only when `path` itself is that file, under its only name, in
///   a folder that is not shared ([`only_name`]).
///
/// An open refused for any other reason (a folder, a file that may not be
/// written) is the answer, and no other way to write is tried. A failure
/// leaves a regular file at `path`, or nothing there, as it was.
pub(super) fn write(
    path: &Path,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> Result<(), Failure> {
    write_as(path, duscope_walk::effective_uid(), write)
}

/// [`write()`], for the effective user `user`.
fn write_as(
    path: &Path,
    user: u32,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> Result<(), Failure> {
    if names_a_descriptor(path) {
        return through(held(path)?, path, write);
    }
    let (bits, widen) = match opened(path, user)? {
        Some(file) => {
            let found = file.metadata().map_err(|e| failed(path, &e))?;
            allowed(path, &found, user)?;
            if !found.is_file() {
                return through(Waiting(file), path, write);
            }
            let bits = kept_bits(found.mode(), found.uid(), user);
            (bits, bits.is_some() && only_name(path, &found))
        }
        None => (None, false),
    };
    let digits = || RandomState::new().hash_one(std::process::id());
    replace_with(path, bits, widen, digits, write)
}

/// Whether `path` itself, no link, is `found`, the regular file its open
/// reached ([`itself`]), and that file's only name, in a folder that is not
/// shared ([`shared`]), by the [`facts`] read of `path` after it. Only then
/// did the user choose its bits for `path`. A symbolic link at `path`, or
/// another name of the file, a hard link at `path` included, may be someone
/// else's choice of which file's bits the output gets. So may the file
/// itself in a shared folder: anyone who may rename a file of the user's can
/// move it there. In a folder that is not shared, whoever may move one there
/// may as well put a FIFO of their own, which is written.
fn only_name(path: &Path, found: &Metadata) -> bool {
    facts(path)
        .is_ok_and(|(at, folder)| itself(&at, found) && at.nlink() == 1 && !shared(folder.mode()))
}

/// The open [`opened`] made, which does not wait, written through as an
/// open that waits would be ([`duscope_walk::write_waiting`]): no flag of it
/// is changed, so one shared with another process is left as it was.
struct Waiting(File);

impl Write for Waiting {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        duscope_walk::write_waiting(&self.0, buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The open [`hold_descriptor`] made of `path`, a descriptor's name, or its
/// failure; a name it did not open is refused, as no descriptor this
/// process started with is known by it.
fn held(path: &Path) -> Result<File, Failure> {
    match HELD.get() {
        Some((named, opened)) if named == path => match opened {
            Ok(file) => file.try_clone().map_err(|e| failed(path, &e)),
            // Its hint given now, for the verb that writes.
            Err(failure) => Err(failure.clone().hint(write_hint(WriteTo::Writable))),
        },
        _ => Err(Failure::new(
            Exit::Runtime,
            "io_error",
            format!(
                "cannot write {}: not a descriptor duscope was started with",
                path.display()
            ),
        )
        .hint(write_hint(WriteTo::Own))
        .not_retryable()),
    }
}

/// Whether `path` names one of this process's own descriptors:
/// `/dev/stdin`, `/dev/stdout`, `/dev/stderr`, `/dev/fd/N` or
/// `/proc/self/fd/N`, as an absolute path whose empty and `.` components
/// (`/dev//stdout`, `/dev/./stdout`) are dropped, which changes no path's
/// meaning. Nothing else is normalised (no `..`, no link, and no `/` or `/.`
/// at the end, which asks for a folder), so any other name, a link to one of
/// these included, is a file's.
fn names_a_descriptor(path: &Path) -> bool {
    let Some(path) = path.as_os_str().as_bytes().strip_prefix(b"/") else {
        return false;
    };
    let mut parts: Vec<&[u8]> = path.split(|b| *b == b'/').collect();
    if parts
        .last()
        .is_none_or(|last| last.is_empty() || *last == b".")
    {
        return false;
    }
    parts.retain(|part| !part.is_empty() && *part != b".");
    let number = |n: &[u8]| !n.is_empty() && n.iter().all(u8::is_ascii_digit);
    match parts.as_slice() {
        [b"dev", b"stdin" | b"stdout" | b"stderr"] => true,
        [b"dev", b"fd", n] | [b"proc", b"self", b"fd", n] => number(n),
        _ => false,
    }
}

/// Writes what `write` writes through `file`, the open of `path`, as the
/// bytes come.
fn through(
    file: impl Write,
    path: &Path,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> Result<(), Failure> {
    let mut out = BufWriter::new(file);
    write(&mut out)
        .and_then(|()| out.flush())
        .map_err(|e| failed(path, &e))
}

/// `path` opened to be written, neither made nor emptied, for the effective
/// user `user`; `None` when nothing is there (a symbolic link to nothing
/// included), unless the path names no file (`missing/..`).
///
/// No open of `path` waits ([`duscope_walk::open_to_write_no_wait`]), so
/// nothing at `path` can hold the run in the kernel before what the open
/// reached is checked through its descriptor, by the caller. A FIFO nobody
/// reads fails the open at once. A stat of `path` then serves as a hint:
/// a FIFO the rule refuses ([`not_another_users`]) is refused at once;
/// anything else that is not a FIFO answers with the open's failure; and
/// for a FIFO the rule allows the open is tried again after a pause, from
/// [`FIRST_PAUSE`] doubling to [`LONGEST_PAUSE`], for as long as its reader
/// takes to come. Each open that succeeds is decided through its own
/// descriptor, as the first would have been, so another user who swaps
/// what `path` leads to between the stat and the next open can keep the run
/// trying, and never has it write what the rule refuses. The pauses are
/// sleeps, which Ctrl-C and SIGTERM end as they ended an open that waited:
/// SIGTERM always, Ctrl-C except after the walk of `scan`, `import` or a
/// verb that scans first, whose handler of Ctrl-C stays.
fn opened(path: &Path, user: u32) -> Result<Option<File>, Failure> {
    let mut pause = FIRST_PAUSE;
    let failure = loop {
        let e = match duscope_walk::open_to_write_no_wait(path) {
            Ok(file) => return Ok(Some(file)),
            Err(e) => e,
        };
        if !duscope_walk::nobody_reads(&e) {
            break e;
        }
        match fs::metadata(path) {
            Ok(seen) if seen.file_type().is_fifo() => not_another_users(path, &seen, user)?,
            Ok(_) => break e,
            Err(gone) => break gone,
        }
        before_retry();
        thread::sleep(pause);
        pause = (pause * 2).min(LONGEST_PAUSE);
    };
    if failure.kind() == io::ErrorKind::NotFound && path.file_name().is_some() {
        Ok(None)
    } else {
        Err(failed(path, &failure))
    }
}

/// What a test does between [`opened`]'s stat of a FIFO nobody reads and
/// its next open ([`tests::BEFORE_RETRY`]).
#[cfg(test)]
fn before_retry() {
    if let Some(change) = tests::BEFORE_RETRY.with(|hook| hook.borrow_mut().take()) {
        change();
    }
}

#[cfg(not(test))]
fn before_retry() {}

/// Refuses `found`, what the open of `path` reached, where it is not to be
/// written: a block device or a raw disk ([`not_a_disk`]), for every user,
/// root included, as no output means anything over a disk's first blocks; a
/// character device that [`not_a_linked_device`] refuses; or what
/// [`not_another_users`] refuses.
fn allowed(path: &Path, found: &Metadata, user: u32) -> Result<(), Failure> {
    let kind = found.file_type();
    if kind.is_block_device() {
        return Err(Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot write {}: it is a block device", path.display()),
        )
        .hint(write_hint(WriteTo::Own))
        .not_retryable());
    }
    if kind.is_char_device() {
        not_a_disk(path, duscope_walk::raw_disk(found.rdev()))?;
        return not_a_linked_device(path, found);
    }
    not_another_users(path, found, user)
}

/// Refuses `path`, whose open reached a character device, when `disk`, the
/// answer of [`duscope_walk::raw_disk`], says it is a raw disk, or is the
/// failure to list `/dev`.
fn not_a_disk(path: &Path, disk: io::Result<bool>) -> Result<(), Failure> {
    let (why, again) = match disk {
        Ok(false) => return Ok(()),
        Ok(true) => ("it is a disk".to_owned(), false),
        // A later run may list it.
        Err(e) => (
            format!("cannot list /dev to tell whether it is a disk: {e}"),
            true,
        ),
    };
    let failure = Failure::new(
        Exit::Runtime,
        "io_error",
        format!("cannot write {}: {why}", path.display()),
    )
    .hint(write_hint(WriteTo::Own));
    Err(if again {
        failure
    } else {
        failure.not_retryable()
    })
}

/// Refuses `found`, a character device the open of `path` reached (a
/// terminal, `/dev/null`), when [`device_refused`] holds for the [`facts`]
/// read of `path` after it: whether `path` itself, no link, is that device
/// ([`itself`]), and the mode of its folder as named. For every user, root
/// included, and whoever owns the device: on macOS anyone may hold the other
/// end of a terminal of root's (the legacy pairs, such as `/dev/ptyp0`, mode
/// 0666). When either fact cannot be read (`path` or its folder gone since
/// the open), it is refused.
///
/// The lstat need not see what the open reached, but a swap of `path`
/// between the two cannot show the device itself: only root can make a
/// device that opens, and no one can hard-link one into a shared folder from
/// `/dev`, which is another filesystem.
fn not_a_linked_device(path: &Path, found: &Metadata) -> Result<(), Failure> {
    let why = match facts(path) {
        Ok((at, folder)) if !device_refused(itself(&at, found), folder.mode()) => return Ok(()),
        Ok(_) => "it is a link to a device, in a shared folder",
        Err(_) => "it is a device, no longer at that name",
    };
    Err(Failure::new(
        Exit::Runtime,
        "io_error",
        format!("cannot write {}: {why}", path.display()),
    )
    .hint(write_hint(WriteTo::Own))
    .not_retryable())
}

/// Whether a character device that FILE reached may not be written: FILE's
/// folder, of mode `folder_mode`, is shared ([`shared`]), and FILE is not
/// `itself` the device, which it reached through a link (or through one a
/// swap then hid). Anyone who may make names in the folder may have put
/// that link at FILE, so it is refused, the person's own included: a
/// terminal of theirs would get the output. A device named there only root
/// can have put there. In a folder that is not shared a device is written
/// however FILE reached it: whoever may make names there may as well put a
/// FIFO of their own at FILE, which is written.
fn device_refused(itself: bool, folder_mode: u32) -> bool {
    shared(folder_mode) && !itself
}

/// Whether `at`, an lstat of FILE, is `found`, what the open of FILE
/// reached: the same device and inode, so FILE itself, no link, is it.
fn itself(at: &Metadata, found: &Metadata) -> bool {
    (at.dev(), at.ino()) == (found.dev(), found.ino())
}

/// Whether a folder of mode `mode` is shared: sticky, and its group or
/// every user may write it, so that others may make names in it which the
/// sticky bit keeps theirs. Read from the mode alone: an ACL that lets
/// others write the folder is not.
fn shared(mode: u32) -> bool {
    const STICKY: u32 = 0o1000;
    const BY_GROUP_OR_OTHERS: u32 = 0o022;
    mode & STICKY != 0 && mode & BY_GROUP_OR_OTHERS != 0
}

/// Refuses `found`, what the open of `path` reached (or, before an open
/// that succeeds, what a stat of `path` found), when it is another user's
/// FIFO or regular file and [`refused`] holds for the [`facts`] read of
/// `path` after it: whether `path` is a symbolic link, and its folder as
/// named. When either cannot be read (`path` or its folder gone since the
/// open), it is refused.
///
/// The lstat need not see what the open reached. Someone who may make names
/// in the folder can swap `path` between the two, so that the link the open
/// followed is gone, or hard-link a FIFO there, which is no link to see
/// (macOS lets anyone, to anyone's FIFO on the same volume). In a shared
/// folder neither lets another user's FIFO through: it is refused whatever
/// the lstat says and whoever owns the folder. In a folder that is not
/// shared, whoever may swap `path` may also put a FIFO of their own there by
/// name, which is written, so a link hidden from the lstat gives them no more
/// of the output.
///
/// A regular file needs no such rule: it is replaced, never written in
/// place, so nothing reaches the file a swap or a hard link put at `path`,
/// and in a shared folder the sticky bit keeps it from being replaced by
/// another user.
fn not_another_users(path: &Path, found: &Metadata, user: u32) -> Result<(), Failure> {
    let fifo = found.file_type().is_fifo();
    if !(fifo || found.is_file()) || found.uid() == user {
        return Ok(());
    }
    let kind = if fifo { "FIFO" } else { "file" };
    let why = match facts(path) {
        Ok((at, folder))
            if !refused(
                found.uid(),
                at.is_symlink(),
                folder.uid(),
                folder.mode(),
                user,
                fifo,
            ) =>
        {
            return Ok(());
        }
        Ok((at, _)) if at.is_symlink() => format!("it is a link to another user's {kind}"),
        Ok(_) => format!("it is another user's {kind}, in a shared folder"),
        Err(_) => format!("it is another user's {kind}"),
    };
    Err(Failure::new(
        Exit::Runtime,
        "io_error",
        format!("cannot write {}: {why}", path.display()),
    )
    .hint(write_hint(WriteTo::Own))
    .not_retryable())
}

/// What the rules read of `path`, after its open: an lstat of `path`, which
/// follows no link there, and its folder as named, as that path resolves.
fn facts(path: &Path) -> io::Result<(Metadata, Metadata)> {
    Ok((fs::symlink_metadata(path)?, fs::metadata(folder_of(path))?))
}

/// The folder holding `path`: its parent, or `.` for a bare name.
fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    }
}

/// Whether the person, effective user `user`, may not write a FIFO (`fifo`)
/// or a regular file owned by `owner` that FILE reached, through a symbolic
/// link at FILE when `linked`, FILE's folder owned by `folder_owner` with
/// mode `folder_mode`. Never when it is the person's own. Otherwise it is
/// refused:
/// - through a link, whoever owns FILE's folder and whatever its mode: the
///   link chose another user's FIFO, which would take the output, or their
///   file, whose name and mode they chose. Whoever made the link, what it
///   leads to belongs to someone else, so neither the link's owner nor the
///   folder it leads to needs reading;
/// - named, in a shared folder ([`shared`]): one that its group or every
///   user may write and whose sticky bit lets them make names there but not
///   replace this one. A FIFO is refused whoever owns the folder, as anyone
///   who may make names there may have put the folder owner's FIFO at FILE
///   ([`not_another_users`]); a regular file unless the folder's owner owns
///   it, who may put any file at FILE's name.
///
/// So another user's FIFO or file is refused wherever Linux's rule
/// (`may_create_in_sticky()`, which only an open with `O_CREAT` meets)
/// refuses it with `fs.protected_fifos` and `fs.protected_regular` at 2 (at
/// 1, only in a folder every user may write), on every system and for root
/// too, and through every link besides. For a FIFO it is stricter: Linux's
/// rule allows the folder owner's.
fn refused(
    owner: u32,
    linked: bool,
    folder_owner: u32,
    folder_mode: u32,
    user: u32,
    fifo: bool,
) -> bool {
    owner != user && (linked || (shared(folder_mode) && (fifo || owner != folder_owner)))
}

/// The permission bits the file replacing a regular file of mode `mode`,
/// owned by `owner`, keeps from it: its own, when it is the person's
/// (effective user `user`); none, so the mode a new file gets, when it is
/// another's, whose mode the person never chose.
fn kept_bits(mode: u32, owner: u32, user: u32) -> Option<u32> {
    (owner == user).then_some(mode & 0o777)
}

/// Writes what `write` writes to a temporary file beside `path`
/// ([`temporary_name`], with random `digits`), made only where nothing is at
/// that name ([`create`]), then renames it over `path`, which replaces a
/// link there and never follows one. The file made has `bits` from the
/// start, less what the umask takes, which is given back before the first
/// byte only when `widen`; with none, the mode a new file gets.
///
/// A failure removes the temporary file and leaves `path` as it was. A
/// temporary file that cannot be made is named in it; any failure after it
/// is made names `path`.
fn replace_with(
    path: &Path,
    bits: Option<u32>,
    widen: bool,
    digits: impl FnMut() -> u64,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> Result<(), Failure> {
    let (part, file) = made(path, bits, digits)?;
    let written =
        filled(&file, bits.filter(|_| widen), write).and_then(|()| fs::rename(&part, path));
    written.map_err(|e| {
        if let Err(gone) = fs::remove_file(&part)
            && gone.kind() != io::ErrorKind::NotFound
        {
            log::warn!("cannot remove {}: {gone}", part.display());
        }
        failed(path, &e)
    })
}

/// The temporary file beside `path`, made with `bits` ([`create`]) at the
/// first of [`TRIES`] names, each with new `digits`, where nothing is; the
/// last name tried is named when none can be made.
fn made(
    path: &Path,
    bits: Option<u32>,
    mut digits: impl FnMut() -> u64,
) -> Result<(PathBuf, File), Failure> {
    let Some(name) = path.file_name() else {
        // A regular file is never at a path without a file name.
        return Err(failed(path, &io::ErrorKind::IsADirectory.into()));
    };
    let mut tried = 0;
    loop {
        tried += 1;
        let part = path.with_file_name(temporary_name(name, std::process::id(), digits()));
        match create(&part, bits) {
            Ok(file) => return Ok((part, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tried < TRIES => {}
            Err(e) => return Err(failed(&part, &e)),
        }
    }
}

/// `.<name>.<pid>.<digits>.part`, the digits 16 hexadecimal ones, `name` cut
/// short where whole it would make the name longer than [`NAME_MAX`]: at a
/// character's end when `name` is UTF-8, which macOS's filesystems require
/// of a name.
fn temporary_name(name: &OsStr, pid: u32, digits: u64) -> OsString {
    let end = format!(".{pid}.{digits:016x}.part");
    let name = name.as_bytes();
    let mut kept = name.len().min(NAME_MAX - 1 - end.len());
    if let Ok(text) = std::str::from_utf8(name) {
        while !text.is_char_boundary(kept) {
            kept -= 1;
        }
    }
    let mut temporary = OsString::from(".");
    temporary.push(OsStr::from_bytes(&name[..kept]));
    temporary.push(end);
    temporary
}

/// Makes the temporary file `part` only where nothing is at that name
/// (`O_CREAT|O_EXCL`), so a link planted there is never followed, though its
/// random digits keep others who may write the folder from knowing the name
/// before. Made with `bits`, it is never open to more than they allow, from
/// its first moment: the umask only takes bits away.
fn create(part: &Path, bits: Option<u32>) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    if let Some(bits) = bits {
        options.mode(bits);
    }
    options.open(part)
}

/// Gives the temporary file `file` the permission bits `bits` that the
/// umask took away, where it has any to give back, and writes what `write`
/// writes to it.
fn filled(
    file: &File,
    bits: Option<u32>,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(bits) = bits
        && file.metadata()?.permissions().mode() & 0o777 != bits
    {
        // The umask took some away: given back through the descriptor
        // (fchmod), and only then, as a filesystem that keeps no modes
        // (vfat) refuses a chmod.
        file.set_permissions(Permissions::from_mode(bits))?;
    }
    let mut out = BufWriter::new(file);
    write(&mut out)?;
    out.flush()
}

/// The output's failure to write `path`: one a rerun meets again, where
/// `path` is a directory, is not retryable. Its hint says what to run to
/// have the output in a file that can be written ([`write_hint`]).
fn failed(path: &Path, e: &io::Error) -> Failure {
    let failure = Failure::new(
        Exit::Runtime,
        "io_error",
        format!("cannot write {}: {e}", path.display()),
    )
    .hint(write_hint(WriteTo::Writable));
    if e.kind() == io::ErrorKind::IsADirectory {
        failure.not_retryable()
    } else {
        failure
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::ffi::OsStr;
    use std::fs::{self, File, Metadata, OpenOptions, Permissions};
    use std::io::{self, Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use duscope_testkit::TestEnv;

    use super::{
        NAME_MAX, TRIES, allowed, device_refused, facts, itself, kept_bits, made,
        names_a_descriptor, not_a_disk, not_a_linked_device, not_another_users, only_name, refused,
        replace_with, temporary_name, write, write_as,
    };
    use crate::verbs::Failure;

    thread_local! {
        /// What `opened` does on this thread, once, between its stat of a
        /// FIFO nobody reads and its next open ([`super::before_retry`]).
        pub(super) static BEFORE_RETRY: RefCell<Option<Box<dyn FnOnce()>>> =
            const { RefCell::new(None) };
    }

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The permission bits of `path`.
    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    /// A writer that writes part of an output, then fails.
    fn fails(out: &mut dyn Write) -> io::Result<()> {
        out.write_all(b"half an output")?;
        out.flush()?;
        Err(io::Error::other("the rows could not be read"))
    }

    /// Checks that `failure` names a temporary file of `file`'s, made by this
    /// process: `.<name>.<pid>.<16 hex digits>.part` beside it.
    fn names_a_temporary_file(failure: &Failure, file: &Path) {
        assert_eq!(failure.code, "io_error");
        let start = format!(
            "cannot write {}/.{}.{}.",
            file.parent().unwrap().display(),
            file.file_name().unwrap().to_str().unwrap(),
            std::process::id()
        );
        let digits = failure
            .message
            .strip_prefix(&start)
            .and_then(|rest| rest.split_once(".part: "))
            .map(|(digits, _)| digits);
        assert!(
            digits.is_some_and(|d| d.len() == 16 && d.bytes().all(|b| b.is_ascii_hexdigit())),
            "{}",
            failure.message
        );
    }

    #[test]
    fn p5_sec_09_a_write_that_fails_leaves_the_file_as_it_was_and_no_temporary_file() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        // A private file, and nothing.
        let file = dir.join("out.json");
        fs::write(&file, b"before").unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        let failure = write(&file, fails).unwrap_err();
        assert_eq!(failure.code, "io_error");
        assert!(
            failure
                .message
                .starts_with(&format!("cannot write {}: ", file.display())),
            "{}",
            failure.message
        );
        assert_eq!(fs::read(&file).unwrap(), b"before");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(names(&dir), ["out.json"]);
        let new = dir.join("new.json");
        assert_eq!(write(&new, fails).unwrap_err().code, "io_error");
        assert_eq!(names(&dir), ["out.json"]);
        // Written whole, it replaces the file.
        write(&file, |out| out.write_all(b"after")).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"after");
        assert_eq!(names(&dir), ["out.json"]);
    }

    /// The temporary name of `file` with `digits`, in this process.
    fn part(file: &Path, digits: u64) -> PathBuf {
        file.with_file_name(temporary_name(
            file.file_name().unwrap(),
            std::process::id(),
            digits,
        ))
    }

    #[test]
    fn p5_sec_09_a_temporary_name_taken_is_tried_again_with_new_digits() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let victim = dir.join("victim");
        fs::write(&victim, b"mine").unwrap();
        let file = dir.join("out.json");
        fs::write(&file, b"before").unwrap();
        // The first names tried, taken by links to another file.
        for digits in 1..4 {
            symlink(&victim, part(&file, digits)).unwrap();
        }
        let mut next = 0;
        let digits = || {
            next += 1;
            next
        };
        replace_with(&file, Some(0o600), true, digits, |out| {
            out.write_all(b"after")
        })
        .unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"after");
        assert_eq!(mode(&file), 0o600);
        // No link was followed, and what this run did not make is left where
        // it is.
        assert_eq!(fs::read(&victim).unwrap(), b"mine");
        for digits in 1..4 {
            assert_eq!(fs::read_link(part(&file, digits)).unwrap(), victim);
        }
        assert_eq!(names(&dir).len(), 5, "{:?}", names(&dir));
    }

    #[test]
    fn p5_sec_09_each_write_draws_new_digits() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let file = dir.join("out.json");
        let start = format!(".out.json.{}.", std::process::id());
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..3 {
            write(&file, |out| {
                // The temporary file, there while the output is written.
                seen.extend(
                    names(&dir)
                        .into_iter()
                        .filter(|n| Path::new(n).extension().is_some_and(|e| e == "part")),
                );
                out.write_all(b"after")
            })
            .unwrap();
        }
        assert_eq!(seen.len(), 3, "{seen:?}");
        for name in &seen {
            let digits = name
                .strip_prefix(&start)
                .and_then(|rest| rest.strip_suffix(".part"));
            assert!(
                digits.is_some_and(|d| d.len() == 16 && d.bytes().all(|b| b.is_ascii_hexdigit())),
                "{name}"
            );
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 3, "the same digits twice: {seen:?}");
        assert_eq!(names(&dir), ["out.json"]);
    }

    #[test]
    fn p5_sec_09_a_temporary_name_taken_fails_the_write_and_is_named() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let victim = dir.join("victim");
        fs::write(&victim, b"mine").unwrap();
        let file = dir.join("out.json");
        fs::write(&file, b"before").unwrap();
        // Every name tried, taken by a link to another file.
        for digits in 1..=u64::from(TRIES) {
            symlink(&victim, part(&file, digits)).unwrap();
        }
        let mut next = 0;
        let digits = || {
            next += 1;
            next
        };
        let failure =
            replace_with(&file, None, false, digits, |out| out.write_all(b"after")).unwrap_err();
        // The last name tried is named.
        let last = part(&file, u64::from(TRIES));
        assert_eq!(failure.code, "io_error");
        assert!(
            failure
                .message
                .starts_with(&format!("cannot write {}: ", last.display())),
            "{}",
            failure.message
        );
        assert_eq!(fs::read(&victim).unwrap(), b"mine");
        assert_eq!(fs::read(&file).unwrap(), b"before");
        for digits in 1..=u64::from(TRIES) {
            assert_eq!(fs::read_link(part(&file, digits)).unwrap(), victim);
        }
        assert_eq!(next, u64::from(TRIES));
    }

    #[test]
    fn p5_sec_09_a_folder_that_takes_no_new_name_fails_even_a_file_that_may_be_written() {
        let env = TestEnv::new();
        let dir = env.tmp_dir().join("closed");
        fs::create_dir(&dir).unwrap();
        let file = dir.join("out.json");
        fs::write(&file, b"before").unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o555)).unwrap();
        if fs::File::create_new(dir.join("probe")).is_ok() {
            eprintln!("skipped: running as root, a mode-555 folder takes new names");
            return;
        }
        // The file may be written, but its replacement cannot be made: the
        // temporary file is the cause, and named, as it is with nothing at
        // FILE.
        let failure = write(&file, |out| out.write_all(b"after")).unwrap_err();
        names_a_temporary_file(&failure, &file);
        assert_eq!(fs::read(&file).unwrap(), b"before");
        let new = dir.join("new.json");
        let failure = write(&new, |out| out.write_all(b"after")).unwrap_err();
        names_a_temporary_file(&failure, &new);
        fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
        assert_eq!(names(&dir), ["out.json"]);
    }

    #[test]
    fn p5_sec_09_a_folder_that_is_not_there_is_named_by_the_temporary_file() {
        let env = TestEnv::new();
        let file = env.tmp_dir().join("missing/out.json");
        let failure = write(&file, |out| out.write_all(b"after")).unwrap_err();
        names_a_temporary_file(&failure, &file);
        assert!(
            failure
                .message
                .ends_with("No such file or directory (os error 2)"),
            "{}",
            failure.message
        );
        assert!(!env.tmp_dir().join("missing").exists());
    }

    #[test]
    fn p5_sec_09_only_the_names_of_a_descriptor_are_written_through_as_they_are() {
        for name in [
            "/dev/stdin",
            "/dev/stdout",
            "/dev/stderr",
            "/dev/fd/0",
            "/dev/fd/3",
            "/dev/fd/255",
            "/proc/self/fd/1",
            "/proc/self/fd/12",
            // Empty and `.` components dropped, which mean nothing.
            "/dev//stdout",
            "//dev/stdout",
            "/dev/./stdout",
            "/./dev/stderr",
            "/dev/fd//1",
            "/dev/./fd/./3",
            "/proc//self/./fd//2",
        ] {
            assert!(names_a_descriptor(Path::new(name)), "{name}");
        }
        // Nothing else normalised: no `..`, no prefix, no folder's `/` at
        // the end, and another process's descriptors are not this one's.
        for name in [
            "/dev/stdout/",
            "/dev/stdout/.",
            "/dev/fd/../stdout",
            "/dev/fd/../x",
            "/dev/../dev/stdout",
            "dev/stdout",
            "./dev/stdout",
            "/private/dev/stdout",
            "/dev/stdout.json",
            "/dev/fd",
            "/dev/fd/",
            "/dev/fd/1/",
            "/dev/fd/1a",
            "/dev/fd/-1",
            "/dev/fd/ 1",
            "/proc/self/fd/",
            "/proc/self/fd/x",
            "/proc/1/fd/1",
            "/proc/thread-self/fd/1",
            "/dev/null",
            "/dev/tty",
            "/",
            "stdout",
            "-",
        ] {
            assert!(!names_a_descriptor(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn p5_sec_09_a_descriptor_name_duscope_did_not_hold_is_refused() {
        // Only the binary holds the open of a descriptor's name, first
        // thing; one it did not hold is no descriptor it started with.
        let failure = write(Path::new("/dev/fd/3"), |out| out.write_all(b"x")).unwrap_err();
        assert_eq!(failure.code, "io_error");
        assert_eq!(
            failure.message,
            "cannot write /dev/fd/3: not a descriptor duscope was started with"
        );
    }

    /// What [`refused`] is asked of: a FIFO, or a regular file.
    const FIFO: bool = true;
    const REGULAR: bool = false;

    #[test]
    fn p5_sec_09_another_users_fifo_or_file_in_a_shared_sticky_folder_is_refused() {
        const ME: u32 = 501;
        const OTHER: u32 = 502;
        const ROOT: u32 = 0;
        // FILE named, not a link.
        const NAMED: bool = false;
        for kind in [FIFO, REGULAR] {
            // /tmp: root's, sticky, every user may write.
            assert!(refused(OTHER, NAMED, ROOT, 0o1777, ME, kind));
            // Root too: the kernel's rule binds root.
            assert!(refused(OTHER, NAMED, ROOT, 0o1777, ROOT, kind));
            // Sticky and its group may write it (2, not 1).
            assert!(refused(OTHER, NAMED, ROOT, 0o1770, ME, kind));
            assert!(refused(OTHER, NAMED, ROOT, 0o1730, ME, kind));
            assert!(refused(OTHER, NAMED, ROOT, 0o1703, ME, kind));
            // The person's own.
            assert!(!refused(ME, NAMED, ROOT, 0o1777, ME, kind));
            assert!(!refused(ROOT, NAMED, ROOT, 0o1777, ROOT, kind));
            // Not sticky: another user may replace the name anyway.
            assert!(!refused(OTHER, NAMED, ROOT, 0o777, ME, kind));
            assert!(!refused(OTHER, NAMED, ROOT, 0o770, ME, kind));
            // Sticky, and only its owner may write it.
            assert!(!refused(OTHER, NAMED, ROOT, 0o1755, ME, kind));
            assert!(!refused(OTHER, NAMED, ROOT, 0o1700, ME, kind));
        }
        // The folder owner's regular file, which is replaced, never written,
        // and which the sticky bit keeps: allowed.
        assert!(!refused(OTHER, NAMED, OTHER, 0o1777, ME, REGULAR));
        assert!(!refused(OTHER, NAMED, OTHER, 0o1770, ME, REGULAR));
        assert!(!refused(ROOT, NAMED, ROOT, 0o1777, ME, REGULAR));
        // The folder owner's FIFO: refused, as anyone who may make names in
        // the folder may have put it at FILE. Linux's rule allows it.
        assert!(refused(OTHER, NAMED, OTHER, 0o1777, ME, FIFO));
        assert!(refused(OTHER, NAMED, OTHER, 0o1770, ME, FIFO));
        // Root's FIFO in /tmp.
        assert!(refused(ROOT, NAMED, ROOT, 0o1777, ME, FIFO));
        // In a folder of theirs that is not shared, it is allowed.
        assert!(!refused(OTHER, NAMED, OTHER, 0o755, ME, FIFO));
        assert!(!refused(OTHER, NAMED, OTHER, 0o770, ME, FIFO));
        // The rule is asked of FIFOs and regular files alone, in FILE's
        // folder as named. A character device has its own, which reads no
        // owner (device_refused), and a socket cannot be opened.
    }

    #[test]
    fn p5_sec_09_another_users_fifo_or_file_through_a_link_is_refused_whoever_owns_the_folder() {
        const ME: u32 = 501;
        const OTHER: u32 = 502;
        const ROOT: u32 = 0;
        // FILE a symbolic link.
        const LINK: bool = true;
        for kind in [FIFO, REGULAR] {
            // Another user's, whatever FILE's folder: the person's own, not
            // shared (a colleague's file reached by the person's own link),
            // or shared, for root too.
            for mode in [0o755, 0o700, 0o777, 0o1777, 0o1770, 0o1755] {
                assert!(refused(OTHER, LINK, ME, mode, ME, kind), "{mode:o}");
                assert!(refused(OTHER, LINK, ROOT, mode, ME, kind), "{mode:o}");
                assert!(refused(OTHER, LINK, ROOT, mode, ROOT, kind), "{mode:o}");
                // The folder owner's FIFO or file too: whoever made the
                // link, a third user who may write the folder included, what
                // it leads to is not the person's. Named, it is the folder
                // rule's.
                assert!(refused(OTHER, LINK, OTHER, mode, ME, kind), "{mode:o}");
                assert!(refused(ROOT, LINK, ROOT, mode, ME, kind), "{mode:o}");
            }
            // The person's own.
            assert!(!refused(ME, LINK, ROOT, 0o1777, ME, kind));
            assert!(!refused(ME, LINK, OTHER, 0o755, ME, kind));
            assert!(!refused(ROOT, LINK, OTHER, 0o755, ROOT, kind));
        }
        // The folder owner's, named: their file in every folder, their FIFO
        // in one that is not shared.
        for mode in [0o755, 0o700, 0o777, 0o1777, 0o1770, 0o1755] {
            assert!(!refused(OTHER, false, OTHER, mode, ME, REGULAR), "{mode:o}");
            let shared = [0o1777, 0o1770].contains(&mode);
            assert_eq!(
                refused(OTHER, false, OTHER, mode, ME, FIFO),
                shared,
                "{mode:o}"
            );
        }
    }

    #[test]
    fn p5_sec_09_the_rule_reads_whether_file_is_a_link_and_its_folder_as_named() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let below = dir.join("below");
        fs::create_dir(&below).unwrap();
        let target = below.join("target");
        fs::write(&target, b"theirs").unwrap();
        let ino = |path: &Path| fs::metadata(path).unwrap().ino();
        // A link, seen as one (an lstat), and FILE's own folder, not the
        // folder the link leads to.
        let link = dir.join("latest.json");
        symlink(&target, &link).unwrap();
        let (at, folder) = facts(&link).unwrap();
        assert!(at.is_symlink());
        assert_eq!(folder.ino(), ino(&dir));
        // A name, not a link.
        let (at, folder) = facts(&target).unwrap();
        assert!(!at.is_symlink());
        assert_eq!(at.ino(), ino(&target));
        assert_eq!(folder.ino(), ino(&below));
        // Gone since the open: another user's FIFO or file is refused, and
        // said to be, whatever the stat said, with neither a link nor a
        // shared folder named, as neither was read.
        let gone = dir.join("gone");
        assert!(facts(&gone).is_err());
        let me = duscope_walk::effective_uid();
        let found = fs::metadata(&target).unwrap();
        let failure = not_another_users(&gone, &found, me + 1).unwrap_err();
        assert_eq!(failure.code, "io_error");
        assert_eq!(
            failure.message,
            format!("cannot write {}: it is another user's file", gone.display())
        );
        // Through the link, another user's file, in the folder of the
        // file's own owner: refused, and said to be a link. Named in that
        // folder, which is not shared: allowed. As its owner: allowed.
        let failure = not_another_users(&link, &found, me + 1).unwrap_err();
        assert_eq!(
            failure.message,
            format!(
                "cannot write {}: it is a link to another user's file",
                link.display()
            )
        );
        not_another_users(&target, &found, me + 1).unwrap();
        not_another_users(&gone, &found, me).unwrap();
    }

    #[test]
    fn p5_sec_09_bits_are_kept_from_the_users_own_file_alone() {
        const ME: u32 = 501;
        const OTHER: u32 = 502;
        // The user's own file: its bits, whatever the umask, set-id and
        // sticky bits left out.
        assert_eq!(kept_bits(0o100_600, ME, ME), Some(0o600));
        assert_eq!(kept_bits(0o100_664, ME, ME), Some(0o664));
        assert_eq!(kept_bits(0o104_755, ME, ME), Some(0o755));
        assert_eq!(kept_bits(0o100_644, 0, 0), Some(0o644));
        // Another user's, its mode their choice: none, so the mode a new
        // file gets.
        assert_eq!(kept_bits(0o100_666, OTHER, ME), None);
        assert_eq!(kept_bits(0o100_777, OTHER, ME), None);
        assert_eq!(kept_bits(0o100_600, OTHER, ME), None);
        assert_eq!(kept_bits(0o100_666, OTHER, 0), None);
    }

    /// The modes of what [`write`] makes of `file`, in `dir`: of its
    /// temporary file at the first byte, and of the file it leaves.
    fn modes_written(dir: &Path, file: &Path) -> (u32, u32) {
        let first = Cell::new(None);
        write(file, |out| {
            let part = names(dir)
                .into_iter()
                .find(|name| Path::new(name).extension().is_some_and(|e| e == "part"))
                .unwrap();
            first.set(Some(mode(&dir.join(part))));
            out.write_all(b"after")
        })
        .unwrap();
        (first.get().unwrap(), mode(file))
    }

    #[test]
    fn p5_sec_09_a_link_never_widens_the_output_past_the_umask() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let reference = dir.join("reference");
        File::create(&reference).unwrap();
        let usual = mode(&reference);
        if usual == 0o666 {
            eprintln!("skipped: the umask takes nothing from a new file's 0666");
            return;
        }
        // The user's own file, more open than a new one, outside FILE's
        // folder.
        let open = dir.join("open");
        fs::write(&open, b"mine").unwrap();
        fs::set_permissions(&open, Permissions::from_mode(0o666)).unwrap();
        // Shared: 1777 and 1770, sticky and writable by every user or by the
        // group alone. Not shared: 0755, and 0777, writable but not sticky.
        for folder_mode in [0o755, 0o777, 0o1777, 0o1770] {
            let folder = dir.join(format!("{folder_mode:o}"));
            fs::create_dir(&folder).unwrap();
            fs::set_permissions(&folder, Permissions::from_mode(folder_mode)).unwrap();
            let file = folder.join("out.json");
            // A symbolic link, and a hard link: its bits less the umask,
            // from the first byte.
            symlink(&open, &file).unwrap();
            let what = format!("{folder_mode:o}: a symbolic link");
            assert_eq!(modes_written(&folder, &file), (usual, usual), "{what}");
            fs::remove_file(&file).unwrap();
            fs::hard_link(&open, &file).unwrap();
            let what = format!("{folder_mode:o}: a hard link");
            assert_eq!(modes_written(&folder, &file), (usual, usual), "{what}");
            assert_eq!(mode(&open), 0o666, "{what}");
            // FILE itself, a file of the user's own moved there, under its
            // only name: its bits, whatever the umask, from the first byte,
            // but less the umask in a shared folder, where someone else may
            // have moved it.
            fs::remove_file(&file).unwrap();
            let moved = dir.join("moved");
            fs::write(&moved, b"mine").unwrap();
            fs::set_permissions(&moved, Permissions::from_mode(0o666)).unwrap();
            fs::rename(&moved, &file).unwrap();
            let what = format!("{folder_mode:o}: FILE itself");
            let shared = matches!(folder_mode, 0o1777 | 0o1770);
            let bits = if shared { usual } else { 0o666 };
            assert_eq!(modes_written(&folder, &file), (bits, bits), "{what}");
        }
        // A private file stays private, through a link or under two names.
        fs::set_permissions(&open, Permissions::from_mode(0o600)).unwrap();
        let file = dir.join("private.json");
        symlink(&open, &file).unwrap();
        assert_eq!(
            modes_written(&dir, &file),
            (0o600, 0o600),
            "a symbolic link"
        );
        fs::remove_file(&file).unwrap();
        fs::hard_link(&open, &file).unwrap();
        assert_eq!(modes_written(&dir, &file), (0o600, 0o600), "a hard link");
    }

    #[test]
    fn p5_sec_09_another_users_file_is_replaced_with_the_mode_a_new_file_gets() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let me = duscope_walk::effective_uid();
        let reference = dir.join("reference");
        File::create(&reference).unwrap();
        let usual = mode(&reference);
        let bits = if usual == 0o640 { 0o600 } else { 0o640 };
        // A file of the user's own, written as someone else: in a folder
        // that is not shared, so not refused, and its mode is not theirs to
        // keep.
        let file = dir.join("theirs.json");
        fs::write(&file, b"before").unwrap();
        fs::set_permissions(&file, Permissions::from_mode(bits)).unwrap();
        write_as(&file, me + 1, |out| out.write_all(b"after")).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"after");
        assert_eq!(mode(&file), usual);
        // As its owner, the bits are kept.
        fs::set_permissions(&file, Permissions::from_mode(bits)).unwrap();
        write_as(&file, me, |out| out.write_all(b"again")).unwrap();
        assert_eq!(mode(&file), bits);
    }

    #[test]
    fn p5_sec_09_the_temporary_file_is_never_open_to_others_before_its_first_byte() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        // Made with the bits it is to have, before any byte and before any
        // fchmod: the umask (022 where these tests run) only takes bits
        // away. A write-only file shows a mode made without its bits under
        // any umask.
        for bits in [0o600, 0o640, 0o200] {
            let file = dir.join(format!("made-{bits:o}.json"));
            let (part, made) = made(&file, Some(bits), || 1).unwrap();
            drop(made);
            assert_eq!(mode(&part) & !bits, 0, "{bits:o}: made {:o}", mode(&part));
            fs::remove_file(&part).unwrap();
        }
        // And through the writer, at its first byte: a private file's
        // temporary file is private, and a group-writable one's has the bit
        // the umask took away.
        for bits in [0o600, 0o664] {
            let file = dir.join(format!("{bits:o}.json"));
            fs::write(&file, b"before").unwrap();
            fs::set_permissions(&file, Permissions::from_mode(bits)).unwrap();
            let seen = Cell::new(None);
            write(&file, |out| {
                let part = names(&dir)
                    .into_iter()
                    .find(|name| Path::new(name).extension().is_some_and(|e| e == "part"))
                    .unwrap();
                seen.set(Some(mode(&dir.join(part))));
                out.write_all(b"after")
            })
            .unwrap();
            assert_eq!(seen.get(), Some(bits), "{bits:o}");
            assert_eq!(mode(&file), bits, "{bits:o}");
        }
        // A new file: the mode a new file gets, as File::create makes it.
        let reference = dir.join("reference");
        File::create(&reference).unwrap();
        let new = dir.join("new.json");
        write(&new, |out| out.write_all(b"after")).unwrap();
        assert_eq!(mode(&new), mode(&reference));
    }

    #[test]
    fn p5_sec_09_a_temporary_name_fits_in_a_folder_and_ends_on_a_character() {
        let long = "n".repeat(NAME_MAX);
        let accented = format!("{}x", "é".repeat(127));
        let shifted = format!("x{}", "é".repeat(127));
        for (pid, digits) in [
            (1, 0),
            (99_998, 0x0123_4567_89ab_cdef),
            (4_194_304, 0xfedc_ba98_7654_3210),
            (u32::MAX, u64::MAX),
        ] {
            // Short names are kept whole.
            assert_eq!(
                temporary_name(OsStr::new("out.json"), pid, digits),
                format!(".out.json.{pid}.{digits:016x}.part").as_str()
            );
            for name in [&long, &accented, &shifted] {
                let made = temporary_name(OsStr::new(name), pid, digits);
                let made = made.to_str().unwrap_or_else(|| panic!("{pid}: not UTF-8"));
                assert!(made.len() <= NAME_MAX, "{pid}: {} bytes", made.len());
                assert!(made.len() >= NAME_MAX - 1, "{pid}: {} bytes", made.len());
                let kept = made
                    .strip_prefix('.')
                    .and_then(|m| m.strip_suffix(&format!(".{pid}.{digits:016x}.part")))
                    .unwrap();
                assert!(name.starts_with(kept), "{pid}: {made}");
            }
        }
        // A name that is not UTF-8 (Linux holds any bytes) is cut by bytes.
        let bytes = [0xff_u8; NAME_MAX];
        let made = temporary_name(OsStr::from_bytes(&bytes), 4_194_304, 7);
        assert_eq!(made.len(), NAME_MAX);
    }

    #[test]
    fn p5_sec_09_a_block_device_is_refused_for_every_user_and_a_named_character_device_is_not() {
        // A block device's metadata, read by a stat: no test may open one
        // to write, so the refusal is checked on what the open's fstat
        // would say.
        let block = fs::read_dir("/dev")
            .unwrap()
            .filter_map(|entry| fs::symlink_metadata(entry.unwrap().path()).ok())
            .find(|meta| std::os::unix::fs::FileTypeExt::is_block_device(&meta.file_type()));
        let null = fs::metadata("/dev/null").unwrap();
        let me = duscope_walk::effective_uid();
        let at = Path::new("/somewhere/out.json");
        for user in [me, 0] {
            // Named, in `/dev`, which is not a shared folder.
            allowed(Path::new("/dev/null"), &null, user).unwrap();
            let Some(block) = &block else {
                eprintln!("skipped: no block device in /dev");
                continue;
            };
            let failure = allowed(at, block, user).unwrap_err();
            assert_eq!(failure.code, "io_error");
            assert_eq!(
                failure.message,
                "cannot write /somewhere/out.json: it is a block device"
            );
        }
    }

    #[test]
    fn p5_sec_09_a_raw_disk_is_refused_for_every_user_and_no_other_character_device_is() {
        let env = TestEnv::new();
        // FILE in a folder that is not shared, where a character device is
        // written however FILE reached it.
        let file = env.tmp_dir().join("out.json");
        fs::write(&file, b"").unwrap();
        // Every character device here, its metadata read by a stat: no test
        // opens a disk. The raw disks by their names: macOS's first disk and
        // its first slice, which stay (an image attached meanwhile comes and
        // goes, so no other `rdiskN` is asked about), and Linux's SCSI
        // generic and MTD devices.
        let numbered = |name: &str, kind: &str| {
            name.strip_prefix(kind)
                .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
        };
        let mut others = 0;
        for entry in fs::read_dir("/dev").unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let Ok(found) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            let char_device = std::os::unix::fs::FileTypeExt::is_char_device(&found.file_type());
            let disk = matches!(name.as_str(), "rdisk0" | "rdisk0s1")
                || numbered(&name, "sg")
                || numbered(&name, "mtd");
            if !char_device || name.starts_with("rdisk") && !disk {
                continue;
            }
            for user in [duscope_walk::effective_uid(), 0] {
                let answer = allowed(&file, &found, user);
                if disk {
                    let failure = answer.unwrap_err();
                    assert_eq!(failure.code, "io_error");
                    let why = format!("cannot write {}: it is a disk", file.display());
                    assert_eq!(failure.message, why);
                } else {
                    answer.unwrap_or_else(|failure| panic!("{name}: {}", failure.message));
                    others += 1;
                }
            }
        }
        // `/dev/null` and `/dev/tty` at least, for both users.
        assert!(others >= 4, "{others}");
        if !fs::exists("/dev/rdisk0").unwrap() {
            eprintln!("skipped: no /dev/rdisk0 (only macOS names one)");
        }
    }

    #[test]
    fn p5_sec_09_a_device_is_refused_in_a_shared_folder_unless_file_is_the_device_itself() {
        // FILE itself is the device: written in every folder. Named in a
        // shared folder, only root can have put it there; named in `/dev`,
        // it is in a folder that is not shared.
        for mode in [0o700, 0o755, 0o777, 0o1777, 0o1770, 0o1730, 0o1703, 0o1755] {
            assert!(!device_refused(true, mode), "{mode:o}");
        }
        // Reached through a link, or one a swap then hid: refused in a
        // shared folder (sticky, and its group or every user may write it)
        // alone, whoever owns the device or made the link.
        for mode in [0o1777, 0o1770, 0o1730, 0o1703] {
            assert!(device_refused(false, mode), "{mode:o}");
        }
        for mode in [0o700, 0o755, 0o777, 0o770, 0o1755, 0o1700] {
            assert!(!device_refused(false, mode), "{mode:o}");
        }
    }

    #[test]
    fn p5_sec_09_an_output_whose_device_cannot_be_told_from_a_disk_is_refused() {
        let file = Path::new("/somewhere/out.json");
        not_a_disk(file, Ok(false)).unwrap();
        let failure = not_a_disk(file, Err(io::Error::other("no answer"))).unwrap_err();
        assert_eq!(failure.code, "io_error");
        assert_eq!(
            failure.message,
            "cannot write /somewhere/out.json: cannot list /dev to tell whether it is a disk: \
             no answer"
        );
    }

    #[test]
    fn p5_sec_09_file_is_what_its_open_reached_by_device_and_inode() {
        // The roots of two filesystems, under one inode number: what someone
        // who can choose a file's inode number could swap in.
        let roots: Vec<Metadata> = [
            "/",
            "/System/Volumes/VM",
            "/System/Volumes/Preboot",
            "/proc",
            "/sys",
        ]
        .iter()
        .filter_map(|root| fs::symlink_metadata(root).ok())
        .collect();
        let (one, other) = roots
            .iter()
            .flat_map(|one| roots.iter().map(move |other| (one, other)))
            .find(|(one, other)| one.ino() == other.ino() && one.dev() != other.dev())
            .expect("two filesystems whose roots have one inode number");
        assert!(itself(one, one));
        assert!(!itself(one, other));

        let env = TestEnv::new();
        let shared = shared_folder(&env);
        let file = shared.join("file");
        let another = shared.join("another");
        fs::write(&file, b"mine").unwrap();
        fs::write(&another, b"mine").unwrap();
        let (found, not_found) = (
            fs::metadata(&file).unwrap(),
            fs::metadata(&another).unwrap(),
        );
        // A device that FILE itself is, in a shared folder, is written. Only
        // root can make one, so a file stands for it: the rule reads only
        // which file it is.
        not_a_linked_device(&file, &found).unwrap();
        not_a_linked_device(&file, &not_found).unwrap_err();
        // A plain file, under its only name, is not the one the open
        // reached: a swap since put it there.
        fs::set_permissions(&shared, Permissions::from_mode(0o755)).unwrap();
        assert!(only_name(&file, &found));
        assert!(!only_name(&file, &not_found));
    }

    /// Why a device reached through a link in a shared folder is refused.
    const LINKED_DEVICE: &str = "it is a link to a device, in a shared folder";

    #[test]
    fn p5_sec_09_a_link_to_a_device_is_refused_in_a_shared_folder_alone() {
        let env = TestEnv::new();
        let folder = env.tmp_dir().join("folder");
        fs::create_dir(&folder).unwrap();
        // The person's own link, to root's device: neither owner is read.
        let link = folder.join("out.json");
        symlink("/dev/null", &link).unwrap();
        for (mode, shared) in [
            (0o700, false),
            (0o755, false),
            (0o777, false),
            (0o1777, true),
            (0o1770, true),
        ] {
            fs::set_permissions(&folder, Permissions::from_mode(mode)).unwrap();
            let written = write(&link, |out| out.write_all(b"after"));
            if shared {
                let failure = written.unwrap_err();
                assert_eq!(failure.code, "io_error", "{mode:o}");
                let why = format!("cannot write {}: {LINKED_DEVICE}", link.display());
                assert_eq!(failure.message, why, "{mode:o}");
            } else {
                written.unwrap_or_else(|failure| panic!("{mode:o}: {}", failure.message));
            }
            // The link stays, and nothing is made beside it.
            assert!(
                fs::symlink_metadata(&link).unwrap().is_symlink(),
                "{mode:o}"
            );
            assert_eq!(names(&folder), ["out.json"], "{mode:o}");
        }
        fs::set_permissions(&folder, Permissions::from_mode(0o755)).unwrap();
        // Named, it is written: `/dev` is not a shared folder.
        write(Path::new("/dev/null"), |out| out.write_all(b"after")).unwrap();
    }

    #[test]
    fn p5_sec_09_a_device_is_refused_in_a_shared_folder_whatever_a_swap_shows_the_lstat() {
        let env = TestEnv::new();
        let shared = shared_folder(&env);
        // What the open of a link at FILE to `/dev/null` reached, and what
        // the lstat sees there after a swap: a file, a folder, or a link,
        // none of them the device itself.
        let null = fs::metadata("/dev/null").unwrap();
        let file = shared.join("file");
        fs::write(&file, b"theirs").unwrap();
        let folder = shared.join("folder");
        fs::create_dir(&folder).unwrap();
        let link = shared.join("link");
        symlink("/dev/null", &link).unwrap();
        let me = duscope_walk::effective_uid();
        for user in [me, 0] {
            for path in [&file, &folder, &link] {
                let failure = allowed(path, &null, user).unwrap_err();
                let why = format!("cannot write {}: {LINKED_DEVICE}", path.display());
                assert_eq!(failure.message, why, "{user}");
            }
        }
        // Gone since the open: refused, and said to be.
        let gone = shared.join("gone");
        let failure = allowed(&gone, &null, me).unwrap_err();
        assert_eq!(
            failure.message,
            format!(
                "cannot write {}: it is a device, no longer at that name",
                gone.display()
            )
        );
        // In a folder that is not shared, written however it was reached.
        fs::set_permissions(&shared, Permissions::from_mode(0o755)).unwrap();
        for path in [&file, &folder, &link] {
            allowed(path, &null, me).unwrap();
        }
    }

    /// An entry in `/tmp` that a test made, removed when dropped, on failure
    /// too: `/tmp` is the one folder an unprivileged test can reach that is
    /// sticky, writable by every user and another user's (root's). A test
    /// makes one FIFO there, or one symbolic link, uniquely named. One
    /// exists only once its entry is made, so only what the test made is
    /// removed.
    struct InTmp(PathBuf);

    impl InTmp {
        /// A FIFO, mode 0600 from the start so that no other user may open
        /// it, or `None` (said on stderr) when the test runs as root or
        /// `/tmp` is not such a folder.
        fn fifo(env: &TestEnv) -> Option<InTmp> {
            let fifo = InTmp::named("fifo")?;
            let made = env
                .command("mkfifo")
                .args(["-m", "600"])
                .arg(&fifo)
                .status()
                .unwrap();
            assert!(made.success(), "mkfifo {}", fifo.display());
            Some(InTmp(fifo))
        }

        /// A symbolic link to `to`, or `None` as for [`InTmp::fifo`].
        fn link(to: &Path) -> Option<InTmp> {
            let link = InTmp::named("link")?;
            symlink(to, &link).unwrap();
            Some(InTmp(link))
        }

        /// `/tmp/duscope-p5-sec-09-<pid>-<nanos>.<kind>`, not made yet.
        fn named(kind: &str) -> Option<PathBuf> {
            let tmp = fs::metadata("/tmp").unwrap();
            if duscope_walk::effective_uid() == 0 {
                eprintln!("skipped: running as root, whose own files are the folder owner's");
                return None;
            }
            if tmp.uid() != 0 || tmp.mode() & 0o1777 != 0o1777 {
                eprintln!("skipped: /tmp is not root's, sticky and open to every user");
                return None;
            }
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let pid = std::process::id();
            Some(PathBuf::from(format!(
                "/tmp/duscope-p5-sec-09-{pid}-{nanos}.{kind}"
            )))
        }
    }

    impl Drop for InTmp {
        fn drop(&mut self) {
            if let Err(e) = fs::remove_file(&self.0) {
                eprintln!("cannot remove {}: {e}", self.0.display());
            }
        }
    }

    /// A write of a few bytes to `path`, as the effective user `user`.
    fn writes_as(path: &Path, user: u32) -> impl FnOnce() -> Result<(), Failure> + Send + 'static {
        let path = path.to_owned();
        move || write_as(&path, user, |out| out.write_all(b"the output"))
    }

    /// What `run`, a write, answers on a thread. A write held for 10 s
    /// fails the test, after a reader at each of `fifos` (an open that reads
    /// and writes, and never waits) let it go.
    fn within_deadline(
        fifos: &[&Path],
        what: &str,
        run: impl FnOnce() -> Result<(), Failure> + Send + 'static,
    ) -> Result<(), Failure> {
        let (sent, answered) = mpsc::channel();
        thread::spawn(move || sent.send(run()));
        if let Ok(answer) = answered.recv_timeout(Duration::from_secs(10)) {
            return answer;
        }
        let readers: Vec<File> = fifos
            .iter()
            .filter_map(|fifo| OpenOptions::new().read(true).write(true).open(fifo).ok())
            .collect();
        let late = answered.recv_timeout(Duration::from_secs(10));
        drop(readers);
        panic!("{what}: the write was held 10 s by a FIFO nobody read, then {late:?}");
    }

    /// What `reader`, a thread reading `fifo` to its end, read. A reader
    /// that has not ended 10 s after the write did fails the test instead of
    /// holding it: the output went elsewhere, or a writer is still open. An
    /// open for reading and writing, which never waits, lets a reader still
    /// opening the FIFO go first.
    fn read_within(reader: thread::JoinHandle<Vec<u8>>, fifo: &Path, what: &str) -> Vec<u8> {
        let written = Instant::now();
        while !reader.is_finished() {
            if written.elapsed() > Duration::from_secs(10) {
                let both = OpenOptions::new().read(true).write(true).open(fifo);
                drop(both);
                panic!("{what}: the reader had not read to the end 10 s after the write");
            }
            thread::sleep(Duration::from_millis(10));
        }
        reader.join().unwrap()
    }

    /// Checks that `answer` refuses another user's FIFO at `path`, `why`.
    fn refused_fifo(answer: Result<(), Failure>, path: &Path, why: &str, what: &str) {
        let failure = answer.unwrap_err();
        assert_eq!(failure.code, "io_error", "{what}");
        assert_eq!(
            failure.message,
            format!("cannot write {}: {why}", path.display()),
            "{what}"
        );
    }

    /// Why another user's FIFO named in a shared folder is refused.
    const SHARED: &str = "it is another user's FIFO, in a shared folder";

    /// A reader of `fifo`, opened without waiting: an open for reading and
    /// writing makes the FIFO's writer that lets the open for reading go,
    /// then closes.
    fn reading(fifo: &Path) -> File {
        let both = OpenOptions::new()
            .read(true)
            .write(true)
            .open(fifo)
            .unwrap();
        let reader = File::open(fifo).unwrap();
        drop(both);
        reader
    }

    #[test]
    fn p5_sec_09_another_users_fifo_in_tmp_is_refused_at_once_and_never_waited_for() {
        let env = TestEnv::new();
        let Some(fifo) = InTmp::fifo(&env) else {
            return;
        };
        let fifo = &fifo.0;
        // The FIFO is the test's, so for "the person" one more than its uid
        // it is another user's, in a folder neither owns.
        let other = duscope_walk::effective_uid() + 1;
        // Nobody reads it: refused at once, never held in the open.
        let what = "named, nobody reading";
        let answer = within_deadline(&[fifo], what, writes_as(fifo, other));
        refused_fifo(answer, fifo, SHARED, what);
        // Its owner reading: refused by what the open reached, and the
        // reader gets nothing.
        let mut reader = reading(fifo);
        let what = "named, its owner reading";
        refused_fifo(writes_as(fifo, other)(), fifo, SHARED, what);
        let mut read = Vec::new();
        reader.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"", "{what}");
        drop(reader);
        // A link to it in the test's folder, its owner reading: for "the
        // person" the folder owner's FIFO, reached through a link, which is
        // refused whoever owns FILE's folder, as Linux's rule refuses a
        // FIFO in /tmp; the reader gets nothing.
        let dir = env.tmp_dir();
        let link = dir.join("latest.json");
        symlink(fifo, &link).unwrap();
        let mut reader = reading(fifo);
        let what = "through a link in the folder owner's folder";
        let why = "it is a link to another user's FIFO";
        refused_fifo(writes_as(&link, other)(), &link, why, what);
        let mut read = Vec::new();
        reader.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"", "{what}");
        drop(reader);
        // Swapped while the open is tried again: a FIFO the rule allows,
        // nobody reading, then this one. FILE is the same name in a folder
        // of the test's, reached through a link to that folder, which the
        // swap points at /tmp. Each open is decided again, and none waits.
        let own = dir.join("own");
        fs::create_dir(&own).unwrap();
        let name = fifo.file_name().unwrap();
        let allowed = own.join(name);
        let made = env.command("mkfifo").arg(&allowed).status().unwrap();
        assert!(made.success(), "mkfifo {}", allowed.display());
        let folder = dir.join("folder");
        symlink(&own, &folder).unwrap();
        let file = folder.join(name);
        let (swapped, swaps) = mpsc::channel();
        let swap = {
            let (folder, next) = (folder.clone(), dir.join("next"));
            move || {
                symlink("/tmp", &next).unwrap();
                fs::rename(&next, &folder).unwrap();
                swapped.send(()).unwrap();
            }
        };
        let write = writes_as(&file, other);
        let what = "swapped between the stat and the next open";
        let answer = within_deadline(&[&allowed, fifo], what, move || {
            BEFORE_RETRY.with(|hook| *hook.borrow_mut() = Some(Box::new(swap)));
            write()
        });
        refused_fifo(answer, &file, SHARED, what);
        assert_eq!(swaps.try_iter().count(), 1, "{what}: the swap was not made");
    }

    #[test]
    fn p5_sec_09_a_retry_is_decided_through_its_own_descriptor_not_the_stat() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let file = dir.join("out.json");
        let made = env.command("mkfifo").arg(&file).status().unwrap();
        assert!(made.success(), "mkfifo {}", file.display());
        // The person's FIFO, nobody reading: the stat sees a FIFO the rule
        // allows. Between it and the next open, a hard link to another file
        // is renamed over it, so the next open reaches a regular file. That
        // open is decided through its own descriptor: FILE is replaced, and
        // the linked file left as it was. Decided from the stat, a FIFO, it
        // would be written in place, over the linked file's bytes.
        let victim = dir.join("victim");
        let before = b"the victim's bytes, longer than the output".to_vec();
        fs::write(&victim, &before).unwrap();
        let (swapped, swaps) = mpsc::channel();
        let swap = {
            let (file, victim, next) = (file.clone(), victim.clone(), dir.join("next"));
            move || {
                fs::hard_link(&victim, &next).unwrap();
                fs::rename(&next, &file).unwrap();
                swapped.send(()).unwrap();
            }
        };
        let write = writes_as(&file, duscope_walk::effective_uid());
        let what = "a hard link renamed over the FIFO before the retry";
        let answer = within_deadline(&[&file], what, move || {
            BEFORE_RETRY.with(|hook| *hook.borrow_mut() = Some(Box::new(swap)));
            write()
        });
        answer.unwrap();
        assert_eq!(swaps.try_iter().count(), 1, "{what}: the swap was not made");
        assert_eq!(
            fs::read(&victim).unwrap(),
            before,
            "{what}: written in place"
        );
        assert_eq!(fs::read(&file).unwrap(), b"the output", "{what}");
    }

    #[test]
    fn p5_sec_09_a_link_in_tmp_is_judged_by_tmp_never_by_its_targets_folder() {
        let env = TestEnv::new();
        let fifo = env.tmp_dir().join("pipe");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        let other = duscope_walk::effective_uid() + 1;
        // A link in /tmp, root's, to the FIFO in the test's folder: for "the
        // person" one more than the test's uid, another user's FIFO through
        // a link. Refused at once as a link, read as one by the lstat of
        // FILE in /tmp, nobody reading.
        let Some(link) = InTmp::link(&fifo) else {
            return;
        };
        let link = &link.0;
        let what = "a link in /tmp";
        let answer = within_deadline(&[&fifo], what, writes_as(link, other));
        refused_fifo(answer, link, "it is a link to another user's FIFO", what);
        assert!(fs::symlink_metadata(link).unwrap().is_symlink());
    }

    #[test]
    fn p5_sec_09_a_link_to_the_folder_owners_fifo_is_refused_with_its_reader_there() {
        let env = TestEnv::new();
        let dir = env.tmp_dir();
        let fifo = dir.join("pipe");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        // A link in the test's folder to the test's FIFO, whose owner reads
        // it: for "the person" one more than the test's uid, the folder
        // owner's FIFO through a link, which anyone who may write the folder
        // could have made. Refused, and the reader gets nothing. On a
        // thread with a deadline, as a write the rule let through would
        // wait for a reader for ever had this one gone.
        let link = dir.join("latest.json");
        symlink(&fifo, &link).unwrap();
        let other = duscope_walk::effective_uid() + 1;
        let mut reader = reading(&fifo);
        let what = "the folder owner's FIFO through a link";
        let answer = within_deadline(&[&fifo], what, writes_as(&link, other));
        refused_fifo(answer, &link, "it is a link to another user's FIFO", what);
        let mut read = Vec::new();
        reader.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"", "{what}");
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink(), "{what}");
    }

    /// A folder of the test's, sticky and open to every user as `/tmp` is:
    /// for "the person" one more than the test's uid, another user's shared
    /// folder, and the test's FIFOs and files that folder's owner's.
    fn shared_folder(env: &TestEnv) -> PathBuf {
        let shared = env.tmp_dir().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, Permissions::from_mode(0o1777)).unwrap();
        assert_eq!(mode(&shared), 0o1777);
        shared
    }

    #[test]
    fn p5_sec_09_a_fifo_is_refused_in_a_shared_folder_whatever_a_swap_shows_the_lstat() {
        let env = TestEnv::new();
        let shared = shared_folder(&env);
        let fifo = env.tmp_dir().join("pipe");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        // What a swap of FILE's name between the open and the lstat leaves:
        // the open followed a link there to the folder owner's FIFO, and the
        // lstat sees what was swapped in, which is no link.
        let found = fs::metadata(&fifo).unwrap();
        let other = duscope_walk::effective_uid() + 1;
        let file = shared.join("file");
        fs::write(&file, b"theirs").unwrap();
        let folder = shared.join("folder");
        fs::create_dir(&folder).unwrap();
        let linked = shared.join("hard-linked");
        fs::hard_link(&fifo, &linked).unwrap();
        for path in [&file, &folder, &linked] {
            let what = format!("swapped for {}", path.display());
            refused_fifo(not_another_users(path, &found, other), path, SHARED, &what);
        }
        // The folder owner's regular file, which is replaced and never
        // written, is allowed there.
        let found = fs::metadata(&file).unwrap();
        not_another_users(&file, &found, other).unwrap();
    }

    #[test]
    fn p5_sec_09_the_folder_owners_fifo_hard_linked_in_their_shared_folder_is_refused() {
        let env = TestEnv::new();
        let fifo = env.tmp_dir().join("pipe");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        // FILE is the FIFO itself, by a second name, which on macOS anyone
        // who may write the folder can make: no link for the lstat to see.
        // Refused, and its reader gets nothing.
        let file = shared_folder(&env).join("out.json");
        fs::hard_link(&fifo, &file).unwrap();
        let other = duscope_walk::effective_uid() + 1;
        let mut reader = reading(&fifo);
        let what = "the folder owner's FIFO, hard-linked";
        let answer = within_deadline(&[&fifo], what, writes_as(&file, other));
        refused_fifo(answer, &file, SHARED, what);
        let mut read = Vec::new();
        reader.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"", "{what}");
    }

    #[test]
    fn p5_sec_09_the_users_own_fifo_waits_for_a_reader_that_comes_late() {
        let env = TestEnv::new();
        let me = duscope_walk::effective_uid();
        let output = b"the whole output".repeat(1000);
        // A FIFO of its own for each way to it, by its name and through a
        // link, so that nothing has read it before. A FIFO read before can
        // still have that reader after its close: a child that another test
        // forked holds a copy of every descriptor of the process until it
        // starts its program (std forks for a command whose environment is
        // cleared and whose program is a bare name, as `TestEnv::command`'s
        // are). The write's open reaches that reader, which goes when the
        // child starts, and the write fails with EPIPE.
        for (name, link) in [("pipe", None), ("linked-pipe", Some("linked"))] {
            let fifo = env.tmp_dir().join(name);
            let made = env.command("mkfifo").arg(&fifo).status().unwrap();
            assert!(made.success(), "mkfifo {}", fifo.display());
            let at = match link {
                Some(link) => {
                    let link = env.tmp_dir().join(link);
                    symlink(&fifo, &link).unwrap();
                    link
                }
                None => fifo.clone(),
            };
            // Nobody reads at the open: the write waits for the reader that
            // comes 0.5 s later, and it gets the whole output.
            let reader = {
                let fifo = fifo.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(500));
                    fs::read(fifo).unwrap()
                })
            };
            write_as(&at, me, |out| out.write_all(&output)).unwrap();
            let what = at.display().to_string();
            assert_eq!(read_within(reader, &fifo, &what), output, "{what}");
        }
    }

    /// Counts in `count` each time [`opened`](super::opened) tries again on
    /// this thread: [`BEFORE_RETRY`] runs once, so it arms itself again.
    fn count_retries(count: Rc<Cell<usize>>) {
        BEFORE_RETRY.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                count.set(count.get() + 1);
                count_retries(count);
            }));
        });
    }

    /// Counted, not timed: the pauses, from 2 ms doubling to 100 ms, make
    /// about 15 tries in the second the reader takes to come, and an open
    /// tried again with no pause tens of thousands.
    #[test]
    fn p5_sec_09_a_fifo_nobody_reads_is_tried_again_after_pauses_not_in_a_loop() {
        let env = TestEnv::new();
        let fifo = env.tmp_dir().join("pipe");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success(), "mkfifo {}", fifo.display());
        let reader = {
            let fifo = fifo.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(1));
                fs::read(fifo).unwrap()
            })
        };
        let retries = Rc::new(Cell::new(0));
        count_retries(Rc::clone(&retries));
        let written = writes_as(&fifo, duscope_walk::effective_uid())();
        BEFORE_RETRY.with(|hook| hook.borrow_mut().take());
        written.unwrap();
        assert_eq!(read_within(reader, &fifo, "a late reader"), b"the output");
        let retries = retries.get();
        assert!(
            (1..100).contains(&retries),
            "{retries} tries in about a second"
        );
    }

    #[test]
    fn p5_sec_09_an_output_larger_than_a_pipe_reaches_a_slow_reader_whole() {
        let env = TestEnv::new();
        let fifo = env.tmp_dir().join("pipe");
        let made = env.command("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success());
        // A reader there before the open, so the open that does not wait
        // opens it: an open for reading and writing lets the open for
        // reading go, then closes.
        let both = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();
        let mut reader = File::open(&fifo).unwrap();
        drop(both);
        let output: Vec<u8> = (0..1_048_576_u32).map(|n| n.to_le_bytes()[0]).collect();
        let (opened, writing) = mpsc::channel();
        let writer = {
            let (fifo, output) = (fifo.clone(), output.clone());
            let me = duscope_walk::effective_uid();
            thread::spawn(move || {
                write_as(&fifo, me, |out| {
                    opened.send(()).unwrap();
                    out.write_all(&output)
                })
            })
        };
        writing.recv_timeout(Duration::from_secs(10)).unwrap();
        // Far more than a pipe holds, read slowly: each write waits for
        // room.
        thread::sleep(Duration::from_millis(200));
        let mut read = Vec::new();
        let mut chunk = [0; 16_384];
        loop {
            let n = reader.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            read.extend_from_slice(&chunk[..n]);
            thread::sleep(Duration::from_millis(2));
        }
        writer.join().unwrap().unwrap();
        assert_eq!(read.len(), output.len());
        assert!(read == output);
    }
}
