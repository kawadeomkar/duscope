//! `clean`'s platform facts on macOS: the Trash, through `NSFileManager`'s
//! `trashItemAtURL:resultingItemURL:error:` (bound by `objc2-foundation`),
//! which moves an item into its volume's Trash (the user's for the startup
//! volume, `.Trashes` on another) and never removes anything; and whether an
//! entry is a firmlink.
//!
//! `NSFileManager` takes a path and no descriptor, and a directory on an
//! item's path swapped for a symbolic link would lead it to another entry.
//! So it is given no path that can be swapped: the item's directory is held
//! open, and named by its id ([`dir_by_id`]). What is left is the item's own
//! name in that directory, which another entry may take just before the
//! move: what moved is checked, and the answer is a failure when it cannot
//! be shown to be the item; nothing is moved back out of the Trash
//! ([`move_held`]). A volume that cannot name a directory by its id (FAT32,
//! exFAT, UDF) keeps its items: they are never moved by path instead
//! ([`TrashError::ByPathOnly`]).
//!
//! Through that name Foundation does not see a file provider's folder, as
//! iCloud Drive, or Desktop and Documents in iCloud: it moves the item out of
//! that folder into the account's Trash, and downloads it first where only
//! iCloud holds its data. So an item a provider keeps is left where it is
//! too ([`provider_keeps`]), and the Finder, which moves it to the
//! provider's own Trash, still can.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSFeatureUnsupportedError, NSFileManager, NSInteger, NSSearchPathDirectory,
    NSSearchPathDomainMask, NSString, NSURL,
};

use super::{ffi, nofollow, volume};
use crate::TrashError;
use crate::platform::posix;
#[cfg(test)]
use crate::platform::posix::unlink::hook;
use crate::platform::posix::unlink::{self, CheckedDir};

/// The startup volume's two mount points: the sealed system volume and the
/// Data volume, which holds the account's home and its Trash.
const STARTUP: [&str; 2] = ["/", "/System/Volumes/Data"];

/// Moves `path`, absolute, to its volume's Trash when its device and inode
/// are `expect`: its directory opened from `/` one component at a time
/// without following a link and held until the move is checked, and
/// everything read of the two read through that directory's descriptor. In a
/// test run (`guarded`) an item on the startup volume is refused:
/// `NSFileManager` puts it in the account's own Trash whatever `HOME` says,
/// so a test moves only items on a disk image it attached.
pub(in crate::platform) fn trash(
    path: &Path,
    expect: (u64, u64),
    guarded: bool,
) -> Result<(), TrashError> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(TrashError::Failed(format!(
            "cannot move {}: it names no entry",
            path.display()
        )));
    };
    let dir = CheckedDir::open(parent).map_err(|e| unlink::not_moved(path, e))?;
    if guarded {
        let mount = volume::of_fd(dir.fd())
            .map_err(|e| TrashError::Failed(format!("cannot read {}: {e}", path.display())))?
            .mount_point;
        if STARTUP.iter().any(|startup| mount == Path::new(startup)) {
            return Err(TrashError::Unavailable(format!(
                "the test environment moves nothing on the startup volume to the Trash, and {} \
                 is on {}",
                path.display(),
                mount.display()
            )));
        }
    }
    // An `NSString` holds text: a path that is not UTF-8 would reach
    // `NSFileManager` changed, naming another entry or none, so it is refused.
    if path.to_str().is_none() {
        return Err(TrashError::Failed(format!(
            "cannot move {}: the Trash takes only UTF-8 paths",
            path.display()
        )));
    }
    // Moving an entry needs its directory writable: refused for that, the
    // volume's Trash is not the matter.
    if !ffi::writable(dir.fd()) {
        return Err(TrashError::Failed(format!(
            "cannot move {}: permission denied on its directory",
            path.display()
        )));
    }
    move_held(path, &dir, name, expect)
}

/// Moves `name` in `dir`, the item at `path`, to the Trash when it is the
/// entry `expect`: named to `NSFileManager` by its directory's id, and
/// checked after the move.
///
/// The check asks the system for the planned entry's path by the entry's own
/// id, and compares it with where `NSFileManager` says it put what it moved:
/// it opens nothing (an entry no one may read, a pipe and a file kept in
/// iCloud are checked as any other) and reads nothing in the Trash, which
/// the privacy protections may refuse. Only where the two differ is what is
/// there read, and found to be the entry, or not.
///
/// What the check cannot show to be the item is never moved back: the path
/// to it runs through folders that are not held (`.Trashes` at a volume's
/// root), and whoever may write that root can make it lead to another entry,
/// which a move back would take. So an entry that took the item's name just
/// before the move stays in the Trash, the answer is a failure that says to
/// look there, and nothing else moves. Whoever may write both the item's
/// folder and that root can still have the check find the planned entry where
/// another was put, and the answer be a success (docs/limits.md).
///
/// An item a file provider keeps ([`provider_keeps`]), asked about once the
/// name by id is shown to lead to the planned entry, is not moved at all;
/// nor is one that only the account's home would tell apart from such an
/// item, where that home cannot be found, is a symbolic link, or holds no
/// `.Trash`.
fn move_held(
    path: &Path,
    dir: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
) -> Result<(), TrashError> {
    let changed = || TrashError::Changed {
        path: path.to_owned(),
    };
    let item = path.display();
    let by_id = match dir_by_id(dir) {
        Ok(Some(by_id)) => by_id,
        Ok(None) => {
            return Err(TrashError::ByPathOnly(format!(
                "{item} was not moved to the Trash: its volume cannot name a folder by its id, \
                 and by its path another item could be moved in its place"
            )));
        }
        Err(Unnamed::Changed) => return Err(changed()),
        // A folder whose own path is past `MAXPATHLEN`, on macOS 26.
        Err(Unnamed::Io(e)) if e.raw_os_error() == Some(libc::ENAMETOOLONG) => {
            return Err(too_long(path));
        }
        Err(Unnamed::Io(e)) => {
            return Err(TrashError::Failed(format!(
                "cannot move {item}: its folder cannot be named by its id: {e}"
            )));
        }
    };
    let volume = ffi::fstatfs(dir.fd()).map_err(|e| {
        TrashError::Failed(format!("cannot move {item}: cannot read its volume: {e}"))
    })?;
    // The item's path, as its held folder's and its name, before anything is
    // looked up through that folder's id: macOS 26 refuses a lookup by id
    // whose path is past `MAXPATHLEN` (`ENAMETOOLONG`), where macOS 27
    // resolves it.
    let folder = unlink::fd_ident(dir.fd())
        .and_then(|held| path_by_id(volume.f_fsid, held.1))
        .map_err(|e| unread(path, &e))?;
    if !fits(&folder.join(name)) {
        return Err(too_long(path));
    }
    // What the name Foundation is given leads to now.
    let url = by_id.join(name);
    #[cfg(test)]
    before(Check::Name);
    if ident(&url).ok() != Some(expect) {
        return Err(changed());
    }
    // Asked of the item now that it is the planned entry: a name that leads
    // nowhere has its Trash refused as a provider's root has (measured).
    if let Some(kept) = provider_keeps(&without_nofollow(&by_id).join(name), expect.0) {
        // Nothing was moved, and what was asked about is still the planned
        // entry, or the answer is that it has changed.
        if !dir.stat(name).is_ok_and(|stat| stat.ident() == expect) {
            return Err(changed());
        }
        return Err(TrashError::ByPathOnly(match kept {
            Kept::Provider => format!(
                "{item} was not moved to the Trash: iCloud or another provider keeps it in sync, \
                 and this move would take it out of the provider's folder, downloading what is \
                 kept online only"
            ),
            Kept::NoHome => format!(
                "{item} was not moved to the Trash: the account's home folder cannot be found, \
                 so whether iCloud or another provider keeps it in sync cannot be told"
            ),
            Kept::LinkedHome => format!(
                "{item} was not moved to the Trash: the account's home folder is a symbolic \
                 link, so whether iCloud or another provider keeps it in sync cannot be told"
            ),
            Kept::NoTrash => format!(
                "{item} was not moved to the Trash: the account's home folder holds no Trash \
                 folder (.Trash), so whether iCloud or another provider keeps it in sync cannot \
                 be told"
            ),
        }));
    }
    #[cfg(test)]
    before(Check::Id);
    // The id, read with the inode in one call, so that the check after the
    // move looks for the planned entry, and never finds another that had its
    // name at this moment where Foundation put what it moved.
    let Some(id) = entry_id(dir, name, expect.1) else {
        return Err(changed());
    };
    let now = || path_by_id(volume.f_fsid, id);
    if !fits(&now().map_err(|e| unread(path, &e))?) {
        return Err(too_long(path));
    }
    #[cfg(test)]
    hook::step(path);
    let moved = match trash_item(&url, path) {
        Ok(moved) => moved,
        // Foundation's words about the item, and never where it is now,
        // which may be outside an MCP client's roots; gone, it has changed.
        Err(e) => {
            let there = dir.stat(name).is_ok_and(|stat| stat.ident() == expect);
            return Err(if there || now().is_ok() { e } else { changed() });
        }
    };
    #[cfg(test)]
    hook::moved();
    let shown = moved.is_some_and(|moved| {
        now().is_ok_and(|at| same_place(&at, &moved))
            || ident(&moved).is_ok_and(|found| found == expect)
    });
    if shown {
        return Ok(());
    }
    Err(TrashError::Failed(format!(
        "what was moved to the Trash from {item} could not be shown to be the item the plan \
         saw: another item may have taken its name just before the move, so look in the Trash, \
         where that item would be"
    )))
}

/// The refusal of the item at `path`, whose path is longer than the Trash
/// can take.
fn too_long(path: &Path) -> TrashError {
    TrashError::Failed(format!(
        "{} was not moved to the Trash: its path is longer than the {} bytes the Trash can take",
        path.display(),
        longest()
    ))
}

/// The refusal of the item at `path` where the system cannot give a path by
/// an id (`e`): too long for it, gone, or unread. Never a move unchecked.
fn unread(path: &Path, e: &io::Error) -> TrashError {
    match e.raw_os_error() {
        Some(libc::ENAMETOOLONG | libc::ENOSPC) => too_long(path),
        Some(libc::ENOENT) => TrashError::Changed {
            path: path.to_owned(),
        },
        _ => TrashError::Failed(format!(
            "cannot move {}: its path cannot be read: {e}",
            path.display()
        )),
    }
}

/// The longest path of an item [`fits`] lets through: `MAXPATHLEN` of
/// `sys/param.h`, its NUL left out, less the prefix that has the lookup
/// follow no link.
fn longest() -> usize {
    const MAXPATHLEN: usize = 1024;
    MAXPATHLEN - 1 - nofollow::nofollow_prefix().len()
}

/// Whether the system can find `at`, the item's path, from the name
/// [`dir_by_id`] gives its folder: for a longer one, Foundation answers that
/// it "doesn't exist" (measured on macOS 27), and past `MAXPATHLEN` macOS 26
/// finds nothing by that name (`ENAMETOOLONG`).
fn fits(at: &Path) -> bool {
    at.as_os_str().len() <= longest()
}

/// The path of the object `id`, an inode or a link's id, of the volume
/// `fsid`, wherever it is now ([`ffi::path_by_id`]).
fn path_by_id(fsid: libc::fsid_t, id: u64) -> io::Result<PathBuf> {
    let at = PathBuf::from(OsString::from_vec(ffi::path_by_id(fsid, id)?));
    #[cfg(test)]
    if BY_ID_LONGEST
        .get()
        .is_some_and(|longest| at.as_os_str().len() > longest)
    {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    Ok(at)
}

#[cfg(test)]
thread_local! {
    /// The longest path the system resolves an id to, on this thread, where
    /// a test has it answer as macOS 26 does past `MAXPATHLEN`: a longer one
    /// is refused (`ENAMETOOLONG`), a lookup through a folder's id
    /// ([`refused_by_id`]) and, the worst case, [`path_by_id`]. `None`: the
    /// system's own answers.
    static BY_ID_LONGEST: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// The refusal a lookup of `path` meets where a test has the system answer
/// as macOS 26 does ([`BY_ID_LONGEST`]): `path` names an entry through a
/// folder's id, and that folder's path and the rest of `path` are longer
/// than the system resolves.
#[cfg(test)]
fn refused_by_id(path: &Path) -> io::Result<()> {
    use std::os::fd::AsFd as _;
    let Some(longest) = BY_ID_LONGEST.get() else {
        return Ok(());
    };
    let root = format!("{}{}/", nofollow::nofollow_prefix(), volfs());
    let Some(rest) = path.to_str().and_then(|path| path.strip_prefix(&root)) else {
        return Ok(());
    };
    let mut parts = rest.splitn(3, '/');
    let (Some(dev), Some(ino)) = (parts.next(), parts.next()) else {
        return Ok(());
    };
    let below = parts.next().map_or(0, |below| below.len() + 1);
    let folder = std::fs::File::open(format!("{root}{dev}/{ino}"))?;
    let fsid = ffi::fstatfs(folder.as_fd())?.f_fsid;
    let ino = ino
        .parse()
        .map_err(|_| io::Error::from_raw_os_error(libc::ENOENT))?;
    if ffi::path_by_id(fsid, ino)?.len() + below > longest {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    Ok(())
}

/// Why [`provider_keeps`] leaves an item where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kept {
    /// Foundation's answer for the item is a file provider's.
    Provider,
    /// The answer would be told apart from a provider's by the account's
    /// home, which cannot be found.
    NoHome,
    /// The account's home is a symbolic link, through which Foundation tells
    /// no provider's folder apart, and the item is on the volume of the link
    /// or of the folder it leads to.
    LinkedHome,
    /// The account's home holds no `.Trash` folder, without which Foundation
    /// names no Trash for any item on the home's volume.
    NoTrash,
}

/// Whether a file provider keeps the item `url` names, an item on the
/// device `dev`, so that a move by that name would take it out of the
/// provider's folder: Foundation names a Trash for it that is neither the
/// account's (`.Trash` in the account's home) nor a volume's `.Trashes` (a
/// provider's own: `~/Desktop/.Trash`, `~/Library/Mobile Documents/.Trash`),
/// or answers that it has none (`NSFeatureUnsupportedError`) on the home's
/// volume: Foundation answers so there for a provider's root (`~/Desktop`,
/// `~/Documents`, `~/Library/Mobile Documents`), and for none of the other
/// items and folders read there (measured). Elsewhere that answer is a
/// volume's: a disk image's before its first move to the Trash. Any other
/// answer is no provider's: the item is moved as any other.
///
/// The home is the account's in the user database ([`account_home`]); never
/// read from Foundation, whose answer for the account's own Trash a
/// process's environment changes (`CFFIXED_USER_HOME`: none, or a volume's
/// `.Trashes`), while its answers for items stay (measured). Foundation
/// tells a provider's item apart by that same record, in the asking
/// process, and in three states of it tells none apart; an item that only
/// the home would tell apart from a provider's then stays ([`Kept`]):
/// - No home: a process that cannot reach the user database is given the
///   account's Trash for every item, a provider's too (measured).
/// - A home whose own entry, its last component, is a symbolic link:
///   Foundation sees no provider's folder under it, and names the account's
///   Trash, spelled through the link, for every item on the link's volume,
///   and a volume's `.Trashes`, or none, for every item on the volume the
///   link leads to, a provider's too (measured, with the record changed in
///   the asking process). An item on either volume stays, whatever the
///   answer but an error; elsewhere the home is the folder the link leads
///   to. A link higher on the home's path hides nothing (measured).
/// - A home that holds no `.Trash` folder (none, or a name there that leads
///   to no folder): Foundation names no Trash for any item on the home's
///   volume, a provider's too (measured, likewise).
///
/// A volume's `.Trashes` moves the item but on a linked home's two volumes.
///
/// `url` names the item through its folder's id without the prefix that has
/// the lookup follow no link: through that prefix Foundation answers the
/// account's Trash for every item (measured). The question reads only:
/// `create:NO` makes no folder.
fn provider_keeps(url: &Path, dev: u64) -> Option<Kept> {
    let answer = trash_for(url);
    if answer == Answer::Unknown {
        return None;
    }
    let recorded = account_home();
    let home = recorded.as_deref().and_then(read_home);
    if let Some(Home::Link { at, to }) = home
        && (dev == at || dev == to.0)
    {
        return Some(Kept::LinkedHome);
    }
    if let Answer::Trash(at) = &answer
        && at.parent().and_then(Path::file_name) == Some(OsStr::new(".Trashes"))
    {
        return None;
    }
    let (Some(recorded), Some(home)) = (recorded, home) else {
        return Some(Kept::NoHome);
    };
    let folder = home.folder();
    match answer {
        Answer::Trash(at) => {
            let accounts = at.file_name() == Some(OsStr::new(".Trash"))
                && at.parent().and_then(followed) == Some(folder);
            (!accounts).then_some(Kept::Provider)
        }
        Answer::Unsupported if folder.0 != dev => None,
        Answer::Unsupported if holds_trash(&recorded) => Some(Kept::Provider),
        Answer::Unsupported => Some(Kept::NoTrash),
        Answer::Unknown => None,
    }
}

/// The account's home: the folder the user database records for the
/// effective user, which holds the account's Trash, as it spells it.
fn account_home() -> Option<PathBuf> {
    let home = home_record(posix::system::effective_uid())?;
    Some(PathBuf::from(OsString::from_vec(home)))
}

/// The home the user database records for the user `uid`.
#[cfg(not(test))]
fn home_record(uid: u32) -> Option<Vec<u8>> {
    ffi::home_of(uid)
}

/// What a test has the user database answer for a user's home.
#[cfg(test)]
type RecordFor = Option<Box<dyn Fn(u32) -> Option<Vec<u8>>>>;

#[cfg(test)]
thread_local! {
    /// What a test has the user database answer for a user's home, on this
    /// thread.
    static RECORD_FOR: std::cell::RefCell<RecordFor> = const { std::cell::RefCell::new(None) };
}

/// The home a test has the user database record for the user `uid`
/// ([`RECORD_FOR`]); where it sets none, the system's empty folder on the
/// startup volume (`/var/empty`), no account's: duscope's own code reads no
/// account's home in a test, and a test that moves an item on a disk image
/// without setting one finds its home off that volume.
#[cfg(test)]
fn home_record(uid: u32) -> Option<Vec<u8>> {
    RECORD_FOR
        .with(|record| record.borrow().as_ref().map(|record| record(uid)))
        .unwrap_or_else(|| Some(b"/var/empty".to_vec()))
}

/// The account's home, as [`provider_keeps`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Home {
    /// Its own entry is no symbolic link: that entry's device and inode.
    Own((u64, u64)),
    /// Its own entry is a symbolic link: the device the link is on, and the
    /// device and inode of the folder it leads to.
    Link { at: u64, to: (u64, u64) },
}

impl Home {
    /// The device and inode of the home's folder.
    fn folder(self) -> (u64, u64) {
        match self {
            Home::Own(own) => own,
            Home::Link { to, .. } => to,
        }
    }
}

/// What the home `recorded` is: its own entry, its last component, read
/// without following a link there (a trailing `/` or `.`, which would have
/// it followed, left out), and where a link leads. `None` where there is no
/// entry, or a link leads nowhere.
fn read_home(recorded: &Path) -> Option<Home> {
    let path: PathBuf = recorded.components().collect();
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() {
        let to = followed(&path)?;
        Some(Home::Link { at: meta.dev(), to })
    } else {
        Some(Home::Own((meta.dev(), meta.ino())))
    }
}

/// Whether `.Trash` in the home `recorded` leads to a folder: where it does
/// not, Foundation names no Trash for any item on the home's volume
/// (measured).
fn holds_trash(recorded: &Path) -> bool {
    std::fs::metadata(recorded.join(".Trash")).is_ok_and(|meta| meta.is_dir())
}

/// The device and inode of what `path` leads to, following links.
fn followed(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// `by_id`, a name [`dir_by_id`] gives, without the prefix that has its
/// lookup follow no link.
fn without_nofollow(by_id: &Path) -> &Path {
    let bytes = by_id.as_os_str().as_bytes();
    let bare = bytes.strip_prefix(nofollow::nofollow_prefix().as_bytes());
    Path::new(OsStr::from_bytes(bare.unwrap_or(bytes)))
}

/// What Foundation answers when asked for the Trash of an item.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    /// The Trash it names.
    Trash(PathBuf),
    /// `NSFeatureUnsupportedError` of the Cocoa domain: none.
    Unsupported,
    /// Any other error, or no path.
    Unknown,
}

/// The Trash `NSFileManager` names for the item `url` names:
/// `URLForDirectory:NSTrashDirectory inDomain:NSUserDomainMask
/// appropriateForURL:create:NO error:`.
#[cfg(not(test))]
fn trash_for(url: &Path) -> Answer {
    foundation_trash_for(url)
}

/// What a test has Foundation answer for an item's Trash.
#[cfg(test)]
type TrashFor = Option<Box<dyn Fn(&Path) -> Answer>>;

#[cfg(test)]
thread_local! {
    /// What a test has Foundation answer for an item's Trash, on this
    /// thread; Foundation's own answer where it sets none.
    static TRASH_FOR: std::cell::RefCell<TrashFor> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn trash_for(url: &Path) -> Answer {
    TRASH_FOR
        .with(|answer| answer.borrow().as_ref().map(|answer| answer(url)))
        .unwrap_or_else(|| foundation_trash_for(url))
}

/// [`trash_for`], as Foundation answers it.
fn foundation_trash_for(url: &Path) -> Answer {
    let Some(text) = url.to_str() else {
        return Answer::Unknown;
    };
    // What Foundation autoreleases during the call is released when it
    // returns, on whichever thread it runs.
    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(text));
        let answer = NSFileManager::defaultManager()
            .URLForDirectory_inDomain_appropriateForURL_create_error(
                NSSearchPathDirectory::TrashDirectory,
                NSSearchPathDomainMask::UserDomainMask,
                Some(&url),
                false,
            );
        match answer {
            Ok(at) => at.path().map_or(Answer::Unknown, |at| {
                Answer::Trash(PathBuf::from(at.to_string()))
            }),
            Err(error)
                if error.domain().to_string() == COCOA_ERROR_DOMAIN
                    && error.code() == NSFeatureUnsupportedError =>
            {
                Answer::Unsupported
            }
            Err(_) => Answer::Unknown,
        }
    })
}

/// The two comparisons of the entry with the plan's before the move.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Check {
    /// What the name `NSFileManager` is given leads to.
    Name,
    /// The entry's id, read through the held directory.
    Id,
}

/// What a test does just before each comparison.
#[cfg(test)]
type Before = Option<Box<dyn FnMut(Check)>>;

#[cfg(test)]
thread_local! {
    /// What a test does just before each comparison.
    static BEFORE: std::cell::RefCell<Before> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn before(check: Check) {
    BEFORE.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(check);
        }
    });
}

/// Where the system names a directory by its id.
#[cfg(not(test))]
fn volfs() -> &'static str {
    "/.vol"
}

#[cfg(test)]
thread_local! {
    /// Where the system names a directory by its id: elsewhere in a test of
    /// a system that does not.
    static VOLFS: std::cell::Cell<&'static str> = const { std::cell::Cell::new("/.vol") };
}

#[cfg(test)]
fn volfs() -> &'static str {
    VOLFS.get()
}

/// Why [`dir_by_id`] gives a folder no name.
#[derive(Debug)]
enum Unnamed {
    /// The folder, or one on the way to it, changed while it was looked up:
    /// a link or a file met (`ELOOP`, `ENOTDIR`), another folder found, or
    /// the folder gone.
    Changed,
    /// The system's error.
    Io(io::Error),
}

/// The path that names `dir` by its id, `/.vol/<device>/<inode>`: the system
/// finds the directory by it, wherever its path leads now. It writes that
/// path out and looks it up within one system call, and from macOS 15.2
/// follows no link in it either ([`nofollow::nofollow_prefix`]).
///
/// `None` where `dir`'s volume cannot name a directory so, and only there:
/// where the volume says it cannot (`VOL_CAP_FMT_PATH_FROM_ID`, read through
/// the descriptor: APFS and HFS+ can, FAT32, exFAT and UDF cannot), or does
/// not say, and where it says it can and the system finds no such name
/// (`ENOENT`) for a folder that is still on the volume: Apple documents
/// `/.vol` as its own (QA1113), so a release may drop it. Any other failure
/// says nothing of the volume ([`Unnamed`]).
fn dir_by_id(dir: &CheckedDir) -> Result<Option<PathBuf>, Unnamed> {
    if !has_ids(dir).map_err(Unnamed::Io)? {
        return Ok(None);
    }
    let held = unlink::fd_ident(dir.fd()).map_err(Unnamed::Io)?;
    let path = format!(
        "{}{}/{}/{}",
        nofollow::nofollow_prefix(),
        volfs(),
        held.0,
        held.1
    );
    let path = PathBuf::from(path);
    match ident(&path) {
        Ok(found) if found == held => Ok(Some(path)),
        Ok(_) => Err(Unnamed::Changed),
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
            // No such name, unless the folder itself has gone.
            let volume = ffi::fstatfs(dir.fd()).map_err(Unnamed::Io)?;
            match ffi::path_by_id(volume.f_fsid, held.1) {
                Ok(_) => Ok(None),
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Err(Unnamed::Changed),
                Err(e) => Err(Unnamed::Io(e)),
            }
        }
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            Err(Unnamed::Changed)
        }
        Err(e) => Err(Unnamed::Io(e)),
    }
}

/// Whether the volume of `dir` says that it can find an object by its id.
fn has_ids(dir: &CheckedDir) -> io::Result<bool> {
    let attrs = libc::attrlist {
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_CAPABILITIES,
        ..ATTRS
    };
    let mut buf = ffi::AttrBuf::new(64);
    // A length, then a `vol_capabilities_attr_t`: what the volume can do and
    // which of it is known, the format's word first in each.
    let word = |buf: &ffi::AttrBuf, at: usize| {
        let word = buf.bytes()[at..at + 4].try_into();
        word.map_or(0, u32::from_ne_bytes)
    };
    ffi::fgetattrlist(dir.fd(), &attrs, &mut buf)?;
    Ok(word(&buf, 4) & word(&buf, 20) & libc::VOL_CAP_FMT_PATH_FROM_ID != 0)
}

/// The id of the link `name` in `dir`, by which the system finds that link
/// and no other of the same file; the inode `expect` where the volume gives
/// links none. `None` when the entry is not the inode `expect`, read in the
/// same call.
fn entry_id(dir: &CheckedDir, name: &OsStr, expect: u64) -> Option<u64> {
    let attrs = libc::attrlist {
        commonattr: libc::ATTR_CMN_FILEID,
        forkattr: libc::ATTR_CMNEXT_LINKID,
        ..ATTRS
    };
    let mut buf = ffi::AttrBuf::new(64);
    let options = libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED;
    let read = posix::with_c_name(name.as_bytes(), |name| {
        ffi::getattrlistat(dir.fd(), name, &attrs, &mut buf, options)
    });
    if read.is_err() {
        return Some(expect);
    }
    // A length, then the two ids.
    let id = |at: usize| {
        let id = buf.bytes()[at..at + 8].try_into();
        id.map_or(0, u64::from_ne_bytes)
    };
    (id(4) == expect).then(|| if id(12) == 0 { expect } else { id(12) })
}

/// An attribute request for nothing.
const ATTRS: libc::attrlist = libc::attrlist {
    bitmapcount: libc::ATTR_BIT_MAP_COUNT,
    reserved: 0,
    commonattr: 0,
    volattr: 0,
    dirattr: 0,
    fileattr: 0,
    forkattr: 0,
};

/// Whether `a` and `b` name one place: one name in one directory, whatever
/// path leads to it, as where the home is reached through a link. Reads
/// nothing in that directory.
fn same_place(a: &Path, b: &Path) -> bool {
    let dir = |path: &Path| path.parent().and_then(|dir| ident(dir).ok());
    a == b || (a.file_name() == b.file_name() && dir(a).is_some() && dir(a) == dir(b))
}

/// The device and inode at `path`, not following a link at it.
fn ident(path: &Path) -> io::Result<(u64, u64)> {
    #[cfg(test)]
    refused_by_id(path)?;
    std::fs::symlink_metadata(path).map(|meta| (meta.dev(), meta.ino()))
}

/// The value of Foundation's `NSCocoaErrorDomain`, the domain of
/// `NSFileManager`'s own errors.
const COCOA_ERROR_DOMAIN: &str = "NSCocoaErrorDomain";

/// Moves what `url`, a path, names with
/// `trashItemAtURL:resultingItemURL:error:`: the item at `path`, as a message
/// names it. Returns where it is now, as Foundation says (`None` where it
/// says nothing). A refusal is told apart by its error's domain and code
/// ([`classify`]), never by its message, which Foundation words, and
/// translates, as it sees fit.
fn trash_item(url: &Path, path: &Path) -> Result<Option<PathBuf>, TrashError> {
    #[cfg(test)]
    if kept_by_test(url) {
        return Err(TrashError::Failed(format!(
            "cannot move {}: the test keeps it",
            path.display()
        )));
    }
    let Some(text) = url_text(url) else {
        return Err(TrashError::Failed(format!(
            "cannot move {}: it names no entry",
            path.display()
        )));
    };
    // What Foundation autoreleases during the call is released when it
    // returns, on whichever thread it runs.
    autoreleasepool(|_| {
        let mut moved = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(
                &NSURL::fileURLWithPath(&NSString::from_str(text)),
                Some(&mut moved),
            )
            .map_err(|error| {
                let domain = error.domain().to_string();
                let code = error.code();
                let said = error.localizedDescription().to_string();
                let message = format!(
                    "cannot move {}: {} ({domain} {code})",
                    path.display(),
                    worded(&said, url, path)
                );
                classify(&domain, code, message)
            })?;
        Ok(moved
            .and_then(|moved| moved.path())
            .map(|moved| PathBuf::from(moved.to_string())))
    })
}

#[cfg(test)]
thread_local! {
    /// The names a test has [`trash_item`] keep, on this thread, in the place
    /// of Foundation's move: where a test sets it, nothing is moved, and each
    /// move fails.
    static MOVES: std::cell::RefCell<Option<Vec<PathBuf>>> =
        const { std::cell::RefCell::new(None) };
}

/// Whether a test keeps `url`, the name Foundation's move would be given,
/// in the place of that move ([`MOVES`]).
#[cfg(test)]
fn kept_by_test(url: &Path) -> bool {
    MOVES.with(|moves| {
        let mut moves = moves.borrow_mut();
        moves
            .as_mut()
            .map(|moves| moves.push(url.to_owned()))
            .is_some()
    })
}

/// Foundation's words for a refused move of what `url` names, without their
/// full stop, with the item's own path, `path`, in the place of `url`.
fn worded(said: &str, url: &Path, path: &Path) -> String {
    let said = said.strip_suffix('.').unwrap_or(said);
    match (url.parent().and_then(Path::to_str), path.parent()) {
        (Some(by_id), Some(dir)) => {
            let plain = by_id.strip_prefix("/.nofollow").unwrap_or(by_id);
            let dir = dir.to_string_lossy();
            said.replace(by_id, &dir).replace(plain, &dir)
        }
        _ => said.to_owned(),
    }
}

/// Moves the entry at `path` by that path, as a test asks `NSFileManager`
/// what it answers on an image.
#[cfg(test)]
fn move_item(path: &Path) -> Result<(), TrashError> {
    trash_item(path, path).map(drop)
}

/// `path` as the text an `NSURL` is made from, when it is UTF-8 and ends in
/// a name. "", "/" and a path ending in ".." end in none: they are refused
/// rather than handed to `NSFileManager` as whatever folder they lead to.
fn url_text(path: &Path) -> Option<&str> {
    path.file_name()?;
    path.to_str()
}

/// What a refused move is, by its `NSError`'s domain and code.
/// `NSFeatureUnsupportedError` (3328) of the Cocoa domain says the volume has
/// no Trash (Apple's `FoundationErrors.h`: "some volumes may not support a
/// Trash folder"; a read-only volume answers it): [`TrashError::Unavailable`],
/// whose hint names `--permanent`. Anything else is [`TrashError::Failed`]:
/// no permission (513, a locked file's too; 257), no such file (4), a Trash
/// that cannot be made (512), and any code not known here, so that no error
/// unforeseen suggests deleting for good.
fn classify(domain: &str, code: NSInteger, message: String) -> TrashError {
    if domain == COCOA_ERROR_DOMAIN && code == NSFeatureUnsupportedError {
        TrashError::Unavailable(message)
    } else {
        TrashError::Failed(message)
    }
}

/// Whether `path` is a firmlink of the System volume, by the system's table
/// of them: a lookup by path resolves a firmlink to the Data volume's
/// directory, whose flags do not carry `SF_FIRMLINK`.
pub(in crate::platform) fn firmlink(path: &Path) -> bool {
    super::firmlinks().iter().any(|link| link.source == path)
}

#[cfg(test)]
mod tests;
