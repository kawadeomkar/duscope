//! The Trash on Linux, by the XDG Trash specification 1.0: an item on the
//! filesystem of the home Trash (`$XDG_DATA_HOME/Trash`, else
//! `~/.local/share/Trash`) goes there; another goes to its volume's own,
//! `$topdir/.Trash/$uid` when an administrator made `$topdir/.Trash` (a
//! directory with the sticky bit, not a link), else `$topdir/.Trash-$uid`.
//! Where the environment names no home Trash, every item goes to its
//! volume's own. Beside the item, in `info/`, a `.trashinfo` file names
//! where it was and when it was moved.
//!
//! A volume's Trash is reached through descriptors, as the item is: its top
//! directory is the highest directory on the way to the item's directory
//! that is on the item's device, held open from the walk that reached that
//! directory from `/`, and `.Trash`, `$uid`, `.Trash-$uid`, `files` and
//! `info` are each made and opened relative to the one above, never through
//! a symbolic link, and checked through their own descriptors. `.Trash`
//! must have the sticky bit; each directory of the user's must be the
//! user's, one the user may read, write and search and no one else may
//! write. A `.Trash/$uid` that fails is passed over for `.Trash-$uid`, as
//! the specification asks; a `.Trash-$uid` that fails leaves the volume
//! without a Trash this user can use.
//!
//! The item is only ever renamed into the Trash, never copied: a volume
//! whose Trash cannot be used or made is [`TrashError::Unavailable`], and
//! nothing is removed in its place. (The `trash` crate's freedesktop backend
//! falls back to copying an item across filesystems into the home Trash and
//! then removing it, so the Trash is in-tree here; macOS calls
//! `NSFileManager` itself.)

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use crate::platform::posix;
use crate::platform::posix::unlink::{self, CheckedDir, RenameError, not_moved};
use crate::{RemoveError, TrashError};

/// The sticky bit of a directory's mode.
const STICKY: u32 = 0o1000;

/// Moves `path`, absolute, to the Trash when its device and inode are
/// `expect`: its directory opened from `/` one component at a time without
/// following a link, the entry read and renamed through that directory's
/// descriptor. In a test run (`guarded`) only an item on the filesystem of
/// the test's `$XDG_DATA_HOME` is moved, into the test's own home Trash.
pub(in crate::platform) fn trash(
    path: &Path,
    expect: (u64, u64),
    guarded: bool,
) -> Result<(), TrashError> {
    trash_to(
        path,
        expect,
        guarded,
        home_trash(guarded, |name| std::env::var_os(name)),
    )
}

/// [`trash`], with `home` the home Trash (`None` where there is none): a
/// test gives one of its own, never reading the environment.
fn trash_to(
    path: &Path,
    expect: (u64, u64),
    guarded: bool,
    home: Option<PathBuf>,
) -> Result<(), TrashError> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(TrashError::Failed(format!(
            "{} has no name",
            path.display()
        )));
    };
    let (parent, top) = CheckedDir::open_with_top(dir).map_err(|e| not_moved(path, e))?;
    unlink::check_entry(&parent, name, expect).map_err(|e| not_moved(path, e))?;
    // The Trash is chosen by the device of the item's directory, read
    // through its descriptor: a rename never leaves that directory's mount,
    // and on overlayfs only a directory reports the overlay's device, a
    // file the device of the layer under it (glib reads the parent's for
    // the same reason).
    let named = home.is_some();
    if let Some(home) = home {
        let failed =
            |e: io::Error| TrashError::Failed(format!("cannot read {}: {e}", path.display()));
        if nearest_dev(&home).map_err(failed)? == parent.dev() {
            return move_into(path, &parent, name, expect, &home, None);
        }
    }
    if guarded {
        return Err(TrashError::Unavailable(if named {
            format!(
                "the test environment moves only items on the filesystem of $XDG_DATA_HOME to \
                 the Trash, and {} is on another",
                path.display()
            )
        } else {
            "the test environment sets no XDG_DATA_HOME: there is no test Trash".to_owned()
        }));
    }
    let uid = posix::system::effective_uid();
    to_volume(path, &parent, name, expect, &top, uid, named)
}

/// Renames `name`, the entry `expect` in `parent` (at `path`), into the
/// Trash of its volume, whose top directory is `top`, for the user `uid`
/// ([`volume_trash`]). `home`: whether the environment names a home Trash,
/// which the error says where it does not.
fn to_volume(
    path: &Path,
    parent: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
    top: &CheckedDir,
    uid: u32,
    home: bool,
) -> Result<(), TrashError> {
    let dirs = volume_trash(top, uid).map_err(|e| {
        TrashError::Unavailable(if home {
            format!(
                "the volume of {} has no Trash this user can use, and cannot be given one: {e}",
                path.display()
            )
        } else {
            format!(
                "neither XDG_DATA_HOME nor HOME names a home Trash, and the volume of {} has no \
                 Trash this user can use: {e}",
                path.display()
            )
        })
    })?;
    move_to(path, parent, name, expect, &dirs, Some(top.path()))
}

/// The home Trash, `$XDG_DATA_HOME/Trash`, else `$HOME/.local/share/Trash`;
/// in a test run (`guarded`) only the one under the test's
/// `$XDG_DATA_HOME`. `env` reads a variable. A value that is not an
/// absolute path is passed over, as the XDG Base Directory specification
/// asks of `XDG_DATA_HOME`: a Trash relative to the working directory would
/// be made wherever the command runs, in the tree being cleaned perhaps.
fn home_trash(guarded: bool, env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |name: &str| env(name).map(PathBuf::from).filter(|dir| dir.is_absolute());
    let data = set("XDG_DATA_HOME").map(|data| data.join("Trash"));
    if guarded {
        return data;
    }
    data.or_else(|| set("HOME").map(|home| home.join(".local/share/Trash")))
}

/// The device of `path`, or of its nearest ancestor that exists: the home
/// Trash is made on first use.
fn nearest_dev(path: &Path) -> std::io::Result<u64> {
    let mut at = Some(path);
    while let Some(dir) = at {
        if let Ok(meta) = fs::metadata(dir) {
            return Ok(meta.dev());
        }
        at = dir.parent();
    }
    fs::metadata("/").map(|m| m.dev())
}

/// The Trash of the volume whose top directory is `top`, held from the walk
/// to the item's directory, for the user `uid`, made if need be:
/// `.Trash/$uid` under an administrator's `.Trash`, else `.Trash-$uid`,
/// each made and opened through `top`'s descriptor, never through a
/// symbolic link, and used only where it, its `files` and its `info` are
/// the user's alone ([`Dirs::own`]). A `.Trash/$uid` that cannot be made
/// or used is passed over for `.Trash-$uid`, as the specification asks.
///
/// # Errors
///
/// Why `.Trash-$uid` cannot be made or used, in words that name no path.
fn volume_trash(top: &CheckedDir, uid: u32) -> io::Result<Dirs> {
    if let Some(shared) = admin_trash(top) {
        let own = OsString::from(uid.to_string());
        if let Ok(dirs) = made(&shared, &own).and_then(|own| Dirs::own(own.fd(), uid)) {
            return Ok(dirs);
        }
    }
    let own = made(top, OsStr::new(&format!(".Trash-{uid}")))?;
    Dirs::own(own.fd(), uid)
}

/// `$topdir/.Trash`, an administrator's: a directory with the sticky bit,
/// opened from `top` without following a link and read through its own
/// descriptor. `None` where there is none such, or it cannot be read.
fn admin_trash(top: &CheckedDir) -> Option<CheckedDir> {
    let shared = top.open_dir(OsStr::new(".Trash")).ok().flatten()?;
    let mode = unlink::fd_entry_stat(shared.fd()).ok()?.mode;
    (mode & STICKY != 0).then_some(shared)
}

/// The directory `name` in `dir`, made with mode 0700 where nothing is at
/// the name and opened without following a link
/// ([`CheckedDir::make_dir`]).
///
/// # Errors
///
/// Why it cannot be, in words that name no path.
fn made(dir: &CheckedDir, name: &OsStr) -> io::Result<CheckedDir> {
    dir.make_dir(name)
        .map_err(|e| pathless(&e))?
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                "its volume's Trash went away as it was made",
            )
        })
}

/// `error`, on the way to a volume's Trash, in words that name no path: an
/// MCP client's roots need not hold the volume's top.
fn pathless(error: &RemoveError) -> io::Error {
    match error {
        RemoveError::Changed { .. } => io::Error::new(
            ErrorKind::NotADirectory,
            "its volume's Trash is not a directory: a symbolic link or a file stands at its name",
        ),
        RemoveError::Io { source, .. } => match source.raw_os_error() {
            Some(errno) => io::Error::from_raw_os_error(errno),
            None => io::Error::new(source.kind(), source.to_string()),
        },
        _ => io::Error::other("its volume's Trash cannot be opened"),
    }
}

/// Whether the directory open on `dir`, `what` in a message, may serve as
/// part of a volume's Trash, read through its descriptor: the user's
/// (`uid`), one the user may read, write and search, and no one else may
/// write. Another user who could write it could put entries of theirs in
/// the user's Trash, or `.trashinfo` files that send an item, when it is
/// put back, where they say. A group or other write bit refuses one
/// (an access list that grants write sets the group's).
///
/// # Errors
///
/// [`ErrorKind::PermissionDenied`] naming what fails; or the read's.
fn held(dir: BorrowedFd<'_>, uid: u32, what: &str) -> io::Result<()> {
    let stat = unlink::fd_entry_stat(dir)?;
    let why = if stat.uid != uid {
        "is another user's"
    } else if stat.mode & 0o022 != 0 {
        "may be written by other users"
    } else if stat.mode & 0o700 != 0o700 {
        "is not one this user may read, write and search"
    } else {
        return Ok(());
    };
    Err(io::Error::new(
        ErrorKind::PermissionDenied,
        format!("{what} {why}"),
    ))
}

/// A Trash's `files` and `info` directories, open.
struct Dirs {
    files: OwnedFd,
    info: OwnedFd,
}

impl Dirs {
    /// Opens the Trash `trash` and its `files` and `info` directories, each
    /// made with mode 0700 if missing and opened through the Trash's
    /// descriptor, never through a symbolic link. A volume's Trash named by
    /// its path (`own`) is reached from `/` one directory at a time without
    /// following a link, as an item is, and held to [`Dirs::own`]'s checks;
    /// the home Trash is made if need be, and is the directory its path
    /// leads to, since `$XDG_DATA_HOME` may be a link.
    fn open(trash: &Path, own: bool) -> io::Result<Dirs> {
        if own {
            let dir = CheckedDir::open(trash).map_err(|e| pathless(&e))?;
            return Dirs::own(dir.fd(), posix::system::effective_uid());
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(trash)?;
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(trash)?;
        Ok(Dirs {
            files: unlink::make_dir_at(dir.as_fd(), c"files")?,
            info: unlink::make_dir_at(dir.as_fd(), c"info")?,
        })
    }

    /// The `files` and `info` directories of the volume's Trash open on
    /// `trash`, made with mode 0700 if missing and opened through its
    /// descriptor, never through a symbolic link: the Trash and each of
    /// them the user's (`uid`) alone ([`held`]).
    fn own(trash: BorrowedFd<'_>, uid: u32) -> io::Result<Dirs> {
        held(trash, uid, "its volume's Trash")?;
        let files = unlink::make_dir_at(trash, c"files")?;
        held(
            files.as_fd(),
            uid,
            "the files directory of its volume's Trash",
        )?;
        let info = unlink::make_dir_at(trash, c"info")?;
        held(
            info.as_fd(),
            uid,
            "the info directory of its volume's Trash",
        )?;
        Ok(Dirs { files, info })
    }
}

/// Renames `name`, the entry `expect` in `parent` (at `path`), into the
/// Trash `trash`, named by its path: the home Trash, or with `top`, the
/// path of its volume's top directory, a volume's Trash ([`Dirs::open`]).
/// `clean` reaches a volume's Trash from the top directory its walk to the
/// item held instead ([`volume_trash`]).
fn move_into(
    path: &Path,
    parent: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
    trash: &Path,
    top: Option<&Path>,
) -> Result<(), TrashError> {
    let dirs = Dirs::open(trash, top.is_some())
        .map_err(|e| TrashError::Failed(format!("cannot move {}: {e}", path.display())))?;
    move_to(path, parent, name, expect, &dirs, top)
}

/// Renames `name`, the entry `expect` in `parent` (at `path`), into the
/// Trash whose directories `dirs` holds, under a name of its own, writing
/// its `.trashinfo` first: the name is taken by creating that file, which
/// only one mover can, and the rename never replaces an entry already at it
/// in `files`. `top` is the volume's top directory for a volume's own
/// Trash, whose `Path` is relative to it.
fn move_to(
    path: &Path,
    parent: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
    dirs: &Dirs,
    top: Option<&Path>,
) -> Result<(), TrashError> {
    let failed = |e: io::Error| TrashError::Failed(format!("cannot move {}: {e}", path.display()));
    let recorded = match top {
        Some(top) => path.strip_prefix(top).unwrap_or(path),
        None => path,
    };
    let record = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        escape(recorded.as_os_str().as_bytes()),
        posix::system::local_time()
    );
    for n in 1..=u32::MAX {
        let mut taken = name.to_owned();
        if n > 1 {
            taken.push(format!(".{n}"));
        }
        let mut info_name = taken.clone();
        info_name.push(".trashinfo");
        let mut file = match unlink::create_at(dirs.info.as_fd(), &info_name) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(failed(e)),
        };
        let forget = || {
            let _ = unlink::unlink_at(dirs.info.as_fd(), &info_name);
        };
        if let Err(e) = file
            .write_all(record.as_bytes())
            .and_then(|()| file.sync_all())
        {
            forget();
            return Err(failed(e));
        }
        drop(file);
        match unlink::rename_checked(parent, name, expect, dirs.files.as_fd(), &taken) {
            Ok(()) => return Ok(()),
            // An entry in `files` whose info file went missing: its name is
            // passed over too.
            Err(RenameError::Taken) => forget(),
            Err(RenameError::Entry(e)) => {
                forget();
                return Err(not_moved(path, e));
            }
            // What took the item's place went to the Trash and could not be
            // moved back: its info file, which says where it was, stays, so
            // the Trash lists it under the item's path. The message names no
            // path in the Trash, which an MCP client's roots need not hold.
            Err(RenameError::Stranded(e)) => {
                return Err(TrashError::Failed(format!(
                    "{} changed while it was being moved to the Trash: the item was not moved, \
                     and what was there in its place went to the Trash and could not be moved \
                     back ({e}), so look in the Trash for what came from that path",
                    path.display()
                )));
            }
            // What moved could not be read again, so it may be the item or
            // what took its place: moved back as the latter is, and if it
            // could not be, its info file stays too.
            Err(RenameError::Unread { read, back: None }) => {
                forget();
                return Err(TrashError::Failed(format!(
                    "{} was not moved to the Trash: what was moved could not be checked after \
                     the move ({read}), so it was moved back",
                    path.display()
                )));
            }
            Err(RenameError::Unread {
                read,
                back: Some(e),
            }) => {
                return Err(TrashError::Failed(format!(
                    "{} could not be checked after the move to the Trash ({read}): what was \
                     moved, the item or an entry that took its place, could not be moved back \
                     ({e}), so look in the Trash for what came from that path",
                    path.display()
                )));
            }
            Err(RenameError::Io(e)) => {
                forget();
                return Err(if e.kind() == ErrorKind::CrossesDevices {
                    TrashError::Unavailable(format!(
                        "{} is on another filesystem than its Trash",
                        path.display()
                    ))
                } else {
                    failed(e)
                });
            }
        }
    }
    Err(TrashError::Failed(format!(
        "no free name for {} in its Trash",
        path.display()
    )))
}

/// `bytes` as a `.trashinfo` file's `Path` writes them: escaped as a URI
/// path (RFC 3986), `/` kept.
fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
    use std::path::{Path, PathBuf};

    use duscope_testkit::TestEnv;

    use super::{escape, home_trash, move_into, to_volume, trash_to};
    use crate::platform::posix;
    use crate::platform::posix::unlink::{CheckedDir, hook};
    use crate::{RemoveError, TrashError};

    #[test]
    fn p4_core_01_a_trashinfo_path_is_escaped_as_a_uri() {
        assert_eq!(
            escape(b"/home/a b/caf\xc3\xa9%"),
            "/home/a%20b/caf%C3%A9%25"
        );
    }

    /// `dir/item/a.bin` to move, and `dir/trash` for a Trash of the test's
    /// own: never a real one.
    fn setup(env: &TestEnv) -> (PathBuf, PathBuf) {
        let dir = fs::canonicalize(env.tmp_dir()).unwrap();
        fs::create_dir_all(dir.join("item")).unwrap();
        fs::write(dir.join("item/a.bin"), b"planned").unwrap();
        (dir.join("item/a.bin"), dir.join("trash"))
    }

    /// `path`'s device and inode, as a plan records them.
    fn ident(path: &Path) -> (u64, u64) {
        let meta = fs::symlink_metadata(path).unwrap();
        (meta.dev(), meta.ino())
    }

    /// Moves `path` into `trash` as `clean` does.
    fn move_to(path: &Path, expect: (u64, u64), trash: &Path) -> Result<(), TrashError> {
        let parent = CheckedDir::open(path.parent().unwrap()).unwrap();
        move_into(
            path,
            &parent,
            path.file_name().unwrap(),
            expect,
            trash,
            None,
        )
    }

    /// The names in the directory `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn p5_core_05_linux_a_name_taken_in_files_is_passed_over_and_its_info_file_removed() {
        let env = TestEnv::new();
        let (file, trash) = setup(&env);
        // An entry in `files` whose info file went missing: the move passes
        // its name over, and leaves no info file of its own for that name.
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::write(trash.join("files/a.bin"), b"trashed before").unwrap();
        move_to(&file, ident(&file), &trash).unwrap();
        assert_eq!(names(&trash.join("files")), ["a.bin", "a.bin.2"]);
        assert_eq!(names(&trash.join("info")), ["a.bin.2.trashinfo"]);
        assert_eq!(fs::read(trash.join("files/a.bin.2")).unwrap(), b"planned");
        assert_eq!(
            fs::read(trash.join("files/a.bin")).unwrap(),
            b"trashed before"
        );
        let info = fs::read_to_string(trash.join("info/a.bin.2.trashinfo")).unwrap();
        assert!(
            info.contains(&format!(
                "\nPath={}\n",
                escape(file.as_os_str().as_encoded_bytes())
            )),
            "{info}"
        );
    }

    #[test]
    fn p5_core_05_linux_a_changed_item_leaves_the_trash_as_it_was() {
        let env = TestEnv::new();
        let (file, trash) = setup(&env);
        let expect = ident(&file);
        // Gone before the move: nothing in the Trash.
        fs::rename(&file, file.with_file_name("a.away")).unwrap();
        fs::write(&file, b"another").unwrap();
        let err = move_to(&file, expect, &trash).unwrap_err();
        assert!(
            matches!(&err, TrashError::Changed { path } if *path == file),
            "{err:?}"
        );
        // Swapped between the check and the rename: what moved comes back,
        // and its info file goes.
        fs::remove_file(&file).unwrap();
        fs::rename(file.with_file_name("a.away"), &file).unwrap();
        let (at, away) = (file.clone(), file.with_file_name("a.away"));
        let _hook = hook::on_step(move |path| {
            if path == at {
                fs::rename(&at, &away).unwrap();
                fs::write(&at, b"swapped in").unwrap();
            }
        });
        let err = move_to(&file, expect, &trash).unwrap_err();
        assert!(matches!(err, TrashError::Changed { .. }), "{err:?}");
        assert_eq!(fs::read(&file).unwrap(), b"swapped in");
        assert!(names(&trash.join("files")).is_empty());
        assert!(names(&trash.join("info")).is_empty());
    }

    /// The names in the Trash `trash`'s `files` and `info` directories,
    /// none where they were never made.
    fn trashed(trash: &Path) -> Vec<String> {
        ["files", "info"]
            .iter()
            .filter(|sub| trash.join(sub).exists())
            .flat_map(|sub| names(&trash.join(sub)))
            .collect()
    }

    #[test]
    fn p5_core_05_linux_the_trash_moves_nothing_through_a_parent_swapped_for_a_symlink() {
        let env = TestEnv::new();
        let (file, _) = setup(&env);
        let item = file.parent().unwrap().to_owned();
        let (away, outside) = (
            item.with_file_name("item.away"),
            item.with_file_name("outside"),
        );
        // Outside, a link of the very file the plan saw: through a symbolic
        // link in place of its directory the path leads to the same device
        // and inode, so only the way there tells them apart.
        fs::create_dir(&outside).unwrap();
        fs::hard_link(&file, outside.join("a.bin")).unwrap();
        let expect = ident(&file);
        // The test's own home Trash, as `clean` under DUSCOPE_TEST_TRASH
        // finds it, never read from the environment.
        let home = env.xdg_data_home().join("Trash");
        let swap = |dir: &Path, away: &Path, to: &Path| {
            fs::rename(dir, away).unwrap();
            symlink(to, dir).unwrap();
        };
        let nothing_moved = || {
            assert!(trashed(&home).is_empty(), "{:?}", trashed(&home));
            for at in [away.join("a.bin"), outside.join("a.bin")] {
                assert_eq!(ident(&at), expect, "{}", at.display());
                assert_eq!(fs::read(&at).unwrap(), b"planned");
            }
        };
        // After the plan, before the move: the item's directory goes, and a
        // link to the outside one takes its place.
        swap(&item, &away, &outside);
        let err = trash_to(&file, expect, true, Some(home.clone())).unwrap_err();
        assert!(
            matches!(&err, TrashError::Changed { path } if *path == item),
            "{err:?}"
        );
        nothing_moved();
        // Put back, then swapped as the way to the item is opened, when its
        // directory is reached.
        fs::remove_file(&item).unwrap();
        fs::rename(&away, &item).unwrap();
        let (at, from, to) = (item.clone(), away.clone(), outside.clone());
        let _hook = hook::on_step(move |path| {
            if path == at {
                swap(&at, &from, &to);
            }
        });
        let err = trash_to(&file, expect, true, Some(home.clone())).unwrap_err();
        assert!(
            matches!(&err, TrashError::Changed { path } if *path == item),
            "{err:?}"
        );
        nothing_moved();
    }

    #[test]
    fn p5_core_05_linux_what_cannot_be_read_after_the_move_is_unchecked_not_changed() {
        let env = TestEnv::new();
        let (file, trash) = setup(&env);
        let expect = ident(&file);
        // What moved cannot be read again in the Trash, as on a stale NFS
        // handle: it may be the item, so it goes back as another entry
        // would, and the error says it was not checked, not that it changed.
        let _unread = hook::unreadable_after_move(libc::ESTALE);
        let err = move_to(&file, expect, &trash).unwrap_err();
        let TrashError::Failed(message) = &err else {
            panic!("{err:?}");
        };
        assert!(
            message.contains("could not be checked after the move") && !message.contains("changed"),
            "{message}"
        );
        assert_eq!(ident(&file), expect);
        assert!(names(&trash.join("files")).is_empty());
        assert!(names(&trash.join("info")).is_empty());
        // Its name taken again once it has moved: it stays in the Trash with
        // its info file, and the error does not call it another entry.
        let taken = file.clone();
        let _again = hook::on_moved(move || fs::write(&taken, b"after").unwrap());
        let err = move_to(&file, expect, &trash).unwrap_err();
        let TrashError::Failed(message) = &err else {
            panic!("{err:?}");
        };
        assert!(
            message.contains("could not be checked after the move")
                && message.contains("could not be moved back")
                && !message.contains("changed"),
            "{message}"
        );
        assert_eq!(ident(&trash.join("files/a.bin")), expect);
        assert_eq!(names(&trash.join("info")), ["a.bin.trashinfo"]);
        assert_eq!(fs::read(&file).unwrap(), b"after");
    }

    #[test]
    fn p5_sec_10_linux_what_cannot_be_moved_back_is_named_by_the_items_path_alone() {
        // `file`'s move, its name taken again once it has moved, so nothing
        // can go back: the message names the item's path, which the Trash
        // lists what it holds under, and no path in the Trash.
        fn stranded(file: &Path, trash: &Path, trashed_as: &str) -> String {
            let taken = file.to_owned();
            let _again = hook::on_moved(move || fs::write(&taken, b"after").unwrap());
            let err = move_to(file, ident(file), trash).unwrap_err();
            let TrashError::Failed(message) = err else {
                panic!("{err:?}");
            };
            assert!(message.starts_with(file.to_str().unwrap()), "{message}");
            assert!(
                message.contains("could not be moved back")
                    && message.ends_with("so look in the Trash for what came from that path"),
                "{message}"
            );
            assert!(!message.contains(trash.to_str().unwrap()), "{message}");
            assert_eq!(fs::read(file).unwrap(), b"after");
            let info = trash.join(format!("info/{trashed_as}.trashinfo"));
            let info = fs::read_to_string(info).unwrap();
            let from = escape(file.as_os_str().as_encoded_bytes());
            assert!(info.contains(&format!("\nPath={from}\n")), "{info}");
            message
        }
        let env = TestEnv::new();
        let (file, trash) = setup(&env);
        // Another entry at the name before the rename: it is what moved.
        let (at, away) = (file.clone(), file.with_file_name("a.away"));
        let swap = hook::on_step(move |path| {
            if path == at {
                fs::rename(&at, &away).unwrap();
                fs::write(&at, b"swapped in").unwrap();
            }
        });
        let message = stranded(&file, &trash, "a.bin");
        drop(swap);
        assert!(message.contains("the item was not moved"), "{message}");
        assert_eq!(fs::read(trash.join("files/a.bin")).unwrap(), b"swapped in");
        // What moved cannot be read again: it may be the item.
        let _unread = hook::unreadable_after_move(libc::ESTALE);
        let message = stranded(&file, &trash, "a.bin.2");
        assert!(!message.contains("was not moved"), "{message}");
        assert_eq!(fs::read(trash.join("files/a.bin.2")).unwrap(), b"after");
    }

    #[test]
    fn p5_sec_10_linux_another_users_trash_is_refused_by_the_items_path_alone() {
        // `/`, root's, in the place of a volume's Trash: refused as another
        // user's before anything is made in it. Root's own test run has none.
        if posix::system::effective_uid() == 0 {
            return;
        }
        let env = TestEnv::new();
        let (file, _) = setup(&env);
        let (parent, root) = (
            CheckedDir::open(file.parent().unwrap()).unwrap(),
            Path::new("/"),
        );
        let name = file.file_name().unwrap();
        let err = move_into(&file, &parent, name, ident(&file), root, Some(root)).unwrap_err();
        let TrashError::Failed(message) = err else {
            panic!("{err:?}");
        };
        assert_eq!(
            message,
            format!(
                "cannot move {}: its volume's Trash is another user's",
                file.display()
            )
        );
    }

    #[test]
    fn p5_core_05_linux_a_trash_reached_through_links_moves_nothing_through_them() {
        let env = TestEnv::new();
        let (file, trash) = setup(&env);
        let elsewhere = file.parent().unwrap().parent().unwrap().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        // `files` a link to another directory: never followed.
        fs::create_dir_all(&trash).unwrap();
        symlink(&elsewhere, trash.join("files")).unwrap();
        let err = move_to(&file, ident(&file), &trash).unwrap_err();
        assert!(matches!(err, TrashError::Failed(_)), "{err:?}");
        assert!(names(&elsewhere).is_empty());
        assert_eq!(fs::read(&file).unwrap(), b"planned");
        // A volume's Trash that is itself a link: never used.
        let volume = file.parent().unwrap().parent().unwrap().join(".Trash-1000");
        symlink(&elsewhere, &volume).unwrap();
        let parent = CheckedDir::open(file.parent().unwrap()).unwrap();
        let top = volume.parent().unwrap().to_owned();
        let err = move_into(
            &file,
            &parent,
            OsStr::new("a.bin"),
            ident(&file),
            &volume,
            Some(&top),
        )
        .unwrap_err();
        assert!(matches!(err, TrashError::Failed(_)), "{err:?}");
        assert!(names(&elsewhere).is_empty());
        assert_eq!(fs::read(&file).unwrap(), b"planned");
    }

    /// What a case makes at the path of a Trash directory, given a
    /// directory of the test's a link may lead to.
    type Make = fn(&Path, &Path);

    /// The user the tests run as, and another, whose Trash directories the
    /// tests can make, owned by the first, and so never the other's.
    fn users() -> (u32, u32) {
        let uid = posix::system::effective_uid();
        (uid, uid.wrapping_add(1))
    }

    /// `path`'s permission bits, the sticky bit among them.
    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// `top/s/Documents/a.bin` to move, under `top`, a directory of the
    /// test's standing as the top of the item's volume; and `elsewhere`, a
    /// directory beside it a link may lead to.
    fn volume(env: &TestEnv) -> (PathBuf, PathBuf, PathBuf) {
        let dir = fs::canonicalize(env.tmp_dir()).unwrap();
        let top = dir.join("top");
        fs::create_dir_all(top.join("s/Documents")).unwrap();
        fs::create_dir_all(dir.join("elsewhere")).unwrap();
        let file = top.join("s/Documents/a.bin");
        fs::write(&file, b"planned").unwrap();
        (file, top, dir.join("elsewhere"))
    }

    /// Moves `file` into the Trash of the volume whose top directory is
    /// `top`, for the user `uid`, as `clean` does once its walk to `file`
    /// has held `top`.
    fn to_top(file: &Path, top: &Path, uid: u32) -> Result<(), TrashError> {
        let parent = CheckedDir::open(file.parent().unwrap()).unwrap();
        let top = CheckedDir::open(top).unwrap();
        let name = file.file_name().unwrap();
        to_volume(file, &parent, name, ident(file), &top, uid, true)
    }

    /// The `Path` line of the `.trashinfo` file `info`.
    fn recorded(info: &Path) -> String {
        let text = fs::read_to_string(info).unwrap();
        let line = text.lines().find(|l| l.starts_with("Path=")).unwrap();
        line["Path=".len()..].to_owned()
    }

    /// The message of an [`TrashError::Unavailable`], after asserting that
    /// `file` was left where it was.
    fn unavailable(result: Result<(), TrashError>, file: &Path) -> String {
        match result {
            Err(TrashError::Unavailable(message)) => {
                assert_eq!(fs::read(file).unwrap(), b"planned", "{message}");
                message
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn p5_walk_11_linux_a_volumes_trash_is_made_for_this_user_alone_at_its_top() {
        let env = TestEnv::new();
        let (file, top, _) = volume(&env);
        let (uid, _) = users();
        to_top(&file, &top, uid).unwrap();
        // No administrator's `.Trash`: `.Trash-$uid`, made with its `files`
        // and `info` for this user alone, and the item's `Path` relative to
        // the volume's top.
        let trash = top.join(format!(".Trash-{uid}"));
        assert!(!top.join(".Trash").exists());
        for dir in [&trash, &trash.join("files"), &trash.join("info")] {
            assert_eq!(mode(dir), 0o700, "{}", dir.display());
            assert_eq!(fs::symlink_metadata(dir).unwrap().uid(), uid);
        }
        assert_eq!(fs::read(trash.join("files/a.bin")).unwrap(), b"planned");
        assert!(fs::symlink_metadata(&file).is_err());
        assert_eq!(
            recorded(&trash.join("info/a.bin.trashinfo")),
            "s/Documents/a.bin"
        );
    }

    #[test]
    fn p5_walk_11_linux_an_administrators_sticky_trash_holds_the_users_own() {
        let env = TestEnv::new();
        let (file, top, _) = volume(&env);
        let (uid, _) = users();
        fs::create_dir(top.join(".Trash")).unwrap();
        chmod(&top.join(".Trash"), 0o1777);
        to_top(&file, &top, uid).unwrap();
        let own = top.join(format!(".Trash/{uid}"));
        assert_eq!(mode(&own), 0o700);
        assert_eq!(fs::read(own.join("files/a.bin")).unwrap(), b"planned");
        assert_eq!(
            recorded(&own.join("info/a.bin.trashinfo")),
            "s/Documents/a.bin"
        );
        assert!(!top.join(format!(".Trash-{uid}")).exists());
    }

    #[test]
    fn p5_walk_11_linux_a_shared_trash_that_fails_the_specifications_checks_is_passed_over() {
        // A `.Trash` without the sticky bit, a link to a sticky directory,
        // and a file: each passed over for `.Trash-$uid`, and nothing made
        // in it or where the link leads.
        let (uid, _) = users();
        let cases: [(&str, Make); 3] = [
            ("not sticky", |shared, _| {
                fs::create_dir(shared).unwrap();
                chmod(shared, 0o777);
            }),
            ("a link", |shared, elsewhere| {
                chmod(elsewhere, 0o1777);
                symlink(elsewhere, shared).unwrap();
            }),
            ("a file", |shared, _| fs::write(shared, b"").unwrap()),
        ];
        for (case, make) in cases {
            let env = TestEnv::new();
            let (file, top, elsewhere) = volume(&env);
            let shared = top.join(".Trash");
            make(&shared, &elsewhere);
            to_top(&file, &top, uid).unwrap();
            let trash = top.join(format!(".Trash-{uid}"));
            assert_eq!(
                fs::read(trash.join("files/a.bin")).unwrap(),
                b"planned",
                "{case}"
            );
            assert!(names(&elsewhere).is_empty(), "{case}");
            if shared.is_dir() && !shared.is_symlink() {
                assert!(names(&shared).is_empty(), "{case}");
            }
        }
    }

    #[test]
    fn p5_walk_11_linux_a_users_trash_in_the_shared_one_that_fails_is_passed_over() {
        // In an administrator's `.Trash`, a `$uid` others may write, and one
        // that is a link: each passed over for `.Trash-$uid`, nothing moved
        // into it or where the link leads.
        let (uid, _) = users();
        let cases: [(&str, Make); 2] = [
            ("open to others", |own, _| {
                fs::create_dir(own).unwrap();
                chmod(own, 0o770);
            }),
            ("a link", |own, elsewhere| symlink(elsewhere, own).unwrap()),
        ];
        for (case, make) in cases {
            let env = TestEnv::new();
            let (file, top, elsewhere) = volume(&env);
            let shared = top.join(".Trash");
            fs::create_dir(&shared).unwrap();
            chmod(&shared, 0o1777);
            let own = shared.join(uid.to_string());
            make(&own, &elsewhere);
            to_top(&file, &top, uid).unwrap();
            let trash = top.join(format!(".Trash-{uid}"));
            assert_eq!(
                fs::read(trash.join("files/a.bin")).unwrap(),
                b"planned",
                "{case}"
            );
            assert!(names(&elsewhere).is_empty(), "{case}");
            if !own.is_symlink() {
                assert!(names(&own).is_empty(), "{case}");
            }
        }
    }

    #[test]
    fn p5_walk_11_linux_a_trash_of_another_user_or_open_to_others_is_refused() {
        let (uid, other) = users();
        // Another user's `.Trash-$uid`, as the directory this test makes is
        // to that user: refused, and nothing moved.
        let env = TestEnv::new();
        let (file, top, _) = volume(&env);
        let message = unavailable(to_top(&file, &top, other), &file);
        assert!(
            message.ends_with("its volume's Trash is another user's"),
            "{message}"
        );
        // No path in the Trash is named: an MCP client's roots need not
        // hold it.
        assert!(!message.contains(".Trash"), "{message}");
        // In an administrator's `.Trash`, another user's `$uid` is passed
        // over, and their `.Trash-$uid` is refused.
        fs::create_dir(top.join(".Trash")).unwrap();
        chmod(&top.join(".Trash"), 0o1777);
        let message = unavailable(to_top(&file, &top, other), &file);
        assert!(message.ends_with("is another user's"), "{message}");
        assert!(names(&top.join(format!(".Trash/{other}"))).is_empty());

        // The user's own, which others may write, or the user may not, or
        // whose `files` or `info` others may write: refused, nothing moved.
        let cases: [(&str, u32, &str); 5] = [
            (
                "",
                0o770,
                "its volume's Trash may be written by other users",
            ),
            (
                "",
                0o702,
                "its volume's Trash may be written by other users",
            ),
            (
                "",
                0o500,
                "its volume's Trash is not one this user may read, write and search",
            ),
            (
                "files",
                0o777,
                "the files directory of its volume's Trash may be written by other users",
            ),
            (
                "info",
                0o720,
                "the info directory of its volume's Trash may be written by other users",
            ),
        ];
        for (sub, bits, said) in cases {
            let env = TestEnv::new();
            let (file, top, _) = volume(&env);
            let trash = top.join(format!(".Trash-{uid}"));
            fs::create_dir(&trash).unwrap();
            chmod(&trash, 0o700);
            if !sub.is_empty() {
                fs::create_dir(trash.join(sub)).unwrap();
            }
            chmod(&trash.join(sub), bits);
            let message = unavailable(to_top(&file, &top, uid), &file);
            assert!(message.ends_with(said), "{sub} {bits:o}: {message}");
            chmod(&trash.join(sub), 0o700);
            for sub in ["files", "info"] {
                if trash.join(sub).exists() {
                    assert!(names(&trash.join(sub)).is_empty(), "{message}");
                }
            }
        }
        // One that others may read and search, but not write, is used.
        let env = TestEnv::new();
        let (file, top, _) = volume(&env);
        let trash = top.join(format!(".Trash-{uid}"));
        fs::create_dir(&trash).unwrap();
        chmod(&trash, 0o755);
        to_top(&file, &top, uid).unwrap();
        assert_eq!(fs::read(trash.join("files/a.bin")).unwrap(), b"planned");
    }

    #[test]
    fn p5_walk_11_linux_a_volumes_trash_reached_through_links_is_refused_and_moves_nothing() {
        let (uid, _) = users();
        // `.Trash-$uid` a link: nothing made where it leads. `files` or
        // `info` a link: the same.
        for at in ["", "files", "info"] {
            let env = TestEnv::new();
            let (file, top, elsewhere) = volume(&env);
            let trash = top.join(format!(".Trash-{uid}"));
            if at.is_empty() {
                symlink(&elsewhere, &trash).unwrap();
            } else {
                fs::create_dir(&trash).unwrap();
                chmod(&trash, 0o700);
                symlink(&elsewhere, trash.join(at)).unwrap();
            }
            let message = unavailable(to_top(&file, &top, uid), &file);
            assert!(names(&elsewhere).is_empty(), "{at}: {message}");
            assert!(!message.contains(".Trash"), "{message}");
        }
    }

    #[test]
    fn p5_walk_11_linux_the_trash_is_made_under_the_top_held_whatever_its_path_leads_to() {
        // Once the way to the item and the volume's top are held, the top's
        // path swapped for a link to another directory leads nothing there:
        // the Trash is made and the item moved under the directory held.
        let env = TestEnv::new();
        let (file, top, elsewhere) = volume(&env);
        let (uid, _) = users();
        let parent = CheckedDir::open(file.parent().unwrap()).unwrap();
        let held = CheckedDir::open(&top).unwrap();
        let expect = ident(&file);
        let away = top.with_file_name("top.away");
        fs::rename(&top, &away).unwrap();
        symlink(&elsewhere, &top).unwrap();
        to_volume(
            &file,
            &parent,
            OsStr::new("a.bin"),
            expect,
            &held,
            uid,
            true,
        )
        .unwrap();
        assert!(names(&elsewhere).is_empty());
        let trash = away.join(format!(".Trash-{uid}"));
        assert_eq!(fs::read(trash.join("files/a.bin")).unwrap(), b"planned");
        assert_eq!(
            recorded(&trash.join("info/a.bin.trashinfo")),
            "s/Documents/a.bin"
        );
    }

    #[test]
    fn p5_walk_11_linux_the_top_is_the_highest_directory_on_the_way_on_its_device() {
        let env = TestEnv::new();
        let (file, _, elsewhere) = volume(&env);
        let dir = file.parent().unwrap();
        let (parent, top) = CheckedDir::open_with_top(dir).unwrap();
        let dev = |path: &Path| fs::metadata(path).unwrap().dev();
        assert_eq!(parent.path(), dir);
        assert_eq!(top.dev(), parent.dev());
        assert_eq!(top.dev(), dev(top.path()));
        assert!(dir.starts_with(top.path()), "{}", top.path().display());
        // Every directory from the top down is on its device, and the one
        // above it, if any, is not.
        for at in dir.ancestors().take_while(|at| at.starts_with(top.path())) {
            assert_eq!(dev(at), top.dev(), "{}", at.display());
        }
        if let Some(above) = top.path().parent() {
            assert_ne!(dev(above), top.dev(), "{}", top.path().display());
        }
        // A directory on the way swapped for a link as the walk reaches it:
        // nothing is held.
        let s = dir.parent().unwrap().to_owned();
        let (at, away, to) = (s.clone(), s.with_file_name("s.away"), elsewhere);
        let _hook = hook::on_step(move |path| {
            if path == at {
                fs::rename(&at, &away).unwrap();
                symlink(&to, &at).unwrap();
            }
        });
        let err = CheckedDir::open_with_top(dir).unwrap_err();
        assert!(
            matches!(&err, RemoveError::Changed { path } if *path == s),
            "{err:?}"
        );
    }

    #[test]
    fn p5_walk_11_linux_a_relative_xdg_data_home_or_home_names_no_home_trash() {
        /// The home Trash where the environment holds `pairs` alone.
        fn home(guarded: bool, pairs: &[(&str, &str)]) -> Option<PathBuf> {
            home_trash(guarded, |name| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| OsString::from(v))
            })
        }
        let absolute = &[("XDG_DATA_HOME", "/d"), ("HOME", "/h")];
        assert_eq!(home(false, absolute), Some(PathBuf::from("/d/Trash")));
        assert_eq!(home(true, absolute), Some(PathBuf::from("/d/Trash")));
        // A relative XDG_DATA_HOME is passed over for the Trash under HOME,
        // as the XDG Base Directory specification asks; a relative HOME
        // names none either, nor does an empty value.
        let relative = &[("XDG_DATA_HOME", "data"), ("HOME", "/h")];
        assert_eq!(
            home(false, relative),
            Some(PathBuf::from("/h/.local/share/Trash"))
        );
        assert_eq!(home(true, relative), None);
        for pairs in [
            &[("XDG_DATA_HOME", "data"), ("HOME", "h")][..],
            &[("XDG_DATA_HOME", ""), ("HOME", "")],
            &[("HOME", "./h")],
            &[],
        ] {
            assert_eq!(home(false, pairs), None, "{pairs:?}");
        }
    }

    /// Mounts `args` (`mount`'s), as root.
    fn mount(env: &TestEnv, args: &[&str]) {
        let out = env.command("mount").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "mount {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Unmounts its path when dropped.
    struct Unmount<'a>(&'a TestEnv, PathBuf);

    impl Drop for Unmount<'_> {
        fn drop(&mut self) {
            let _ = self.0.command("umount").arg(&self.1).output();
        }
    }

    #[test]
    #[ignore = "mounts a tmpfs; root; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_walk_11_linux_an_item_on_a_mount_goes_to_the_trash_at_its_top_held_from_the_walk() {
        let env = TestEnv::new();
        if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1")
            || posix::system::effective_uid() != 0
        {
            eprintln!("skipped: run as root with DUSCOPE_TEST_PLATFORM=1");
            return;
        }
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        // The home Trash, the test's, on the temporary directory's
        // filesystem; a tmpfs mounted below it, the item's volume.
        let home = env.xdg_data_home().join("Trash");
        let mnt = base.join("mnt");
        fs::create_dir_all(&mnt).unwrap();
        mount(&env, &["-t", "tmpfs", "-o", "size=4m", "tmpfs", utf8(&mnt)]);
        let _unmount = Unmount(&env, mnt.clone());
        let victim = base.join("victim");
        let place = |name: &str| {
            fs::create_dir_all(mnt.join("s/Documents")).unwrap();
            fs::create_dir_all(victim.join("Documents")).unwrap();
            let file = mnt.join("s/Documents").join(name);
            fs::write(&file, b"planned").unwrap();
            file
        };
        let trash = mnt.join(".Trash-0");

        // The volume's top is the mount point: `.Trash-0` there, the item's
        // `Path` relative to it, and nothing in the home Trash.
        let file = place("a.bin");
        trash_to(&file, ident(&file), false, Some(home.clone())).unwrap();
        assert_eq!(fs::read(trash.join("files/a.bin")).unwrap(), b"planned");
        assert_eq!(
            recorded(&trash.join("info/a.bin.trashinfo")),
            "s/Documents/a.bin"
        );
        assert!(!home.exists());

        // A directory above the item swapped for a link to another
        // filesystem's directory once the walk has passed it: the Trash is
        // still the one at the top the walk held, and nothing is made where
        // the link leads.
        let file = place("b.bin");
        let expect = ident(&file);
        let (at, away, to) = (mnt.join("s"), mnt.join("s.away"), victim.clone());
        let mut once = Some(mnt.join("s/Documents"));
        let swap = hook::on_step(move |path| {
            if once.as_deref() == Some(path) {
                once = None;
                fs::rename(&at, &away).unwrap();
                symlink(&to, &at).unwrap();
            }
        });
        trash_to(&file, expect, false, Some(home.clone())).unwrap();
        drop(swap);
        assert_eq!(fs::read(trash.join("files/b.bin")).unwrap(), b"planned");
        assert!(names(&victim.join("Documents")).is_empty());
        assert!(!victim.join(".Trash-0").exists());
        fs::remove_file(mnt.join("s")).unwrap();
        fs::rename(mnt.join("s.away"), mnt.join("s")).unwrap();

        // An administrator's sticky `.Trash` at the top: `.Trash/0`.
        fs::create_dir(mnt.join(".Trash")).unwrap();
        chmod(&mnt.join(".Trash"), 0o1777);
        let file = place("c.bin");
        trash_to(&file, ident(&file), false, Some(home.clone())).unwrap();
        assert_eq!(
            fs::read(mnt.join(".Trash/0/files/c.bin")).unwrap(),
            b"planned"
        );

        // Where the environment names no home Trash, the volume's own is
        // used all the same.
        let file = place("d.bin");
        trash_to(&file, ident(&file), false, None).unwrap();
        assert_eq!(
            fs::read(mnt.join(".Trash/0/files/d.bin")).unwrap(),
            b"planned"
        );
        assert!(!home.exists());
    }

    fn utf8(path: &Path) -> &str {
        path.to_str().unwrap()
    }
}
