//! The removal of a test environment's directory, by descriptor.
//!
//! A test may leave a tree deeper than `PATH_MAX` in its directory, which no
//! path reaches: the scanner's test of such a tree builds one. So every
//! directory is opened relative to its parent's descriptor, and every entry
//! is looked at and removed by its name in an open directory; no path longer
//! than the environment's own is ever handed to the kernel. Only the
//! directory being emptied is held open: once it is empty, its parent is
//! opened again through its `..` and must be the directory that was left
//! (its device and inode), so neither the tree's depth nor the limit on open
//! descriptors bounds what is removed.
//!
//! A link is never followed: an entry is looked at without following it and
//! a link is removed as one, and every directory of the tree is opened with
//! `O_NOFOLLOW` and must be the one looked at. A directory a test took the
//! owner's read, write or search permission from gets it back first, through
//! its descriptor once it is open, and where it cannot be opened without the
//! permission, only once it is shown to be the directory looked at. On Linux
//! that is a descriptor opened with `O_PATH | O_NOFOLLOW`, which needs no
//! permission on the directory and is changed through its `/proc/self/fd`
//! entry: Linux's `chmodat` follows a link, and `fchmod` refuses such a
//! descriptor. Without `/proc` the directory is left in place, named. On
//! macOS it is a look at the entry a moment before a change that does not
//! follow a link either; a directory renamed in between the two would get
//! the owner's permission, never a link's target.
//!
//! A directory on another device than the tree's root, a mount a test failed
//! to undo, is left in place with what it holds, and so is each directory
//! above it. A bind mount of the same device is entered like any directory:
//! its device number cannot tell it from the tree.

use std::ffi::{CStr, CString, OsStr};
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

/// The most of what a removal left that its message lists.
const LISTED: usize = 10;

/// A directory being emptied.
struct Level {
    /// Its path, for what is said of it.
    path: PathBuf,
    /// Its name in its parent.
    name: CString,
    /// What it was when it was opened: its device and inode are what the
    /// climb back to it checks.
    stat: Stat,
    /// The names it holds that are still to remove, listed whole when it
    /// was opened: a directory read while it shrinks may skip entries.
    names: Vec<CString>,
    /// Whether something below it is left in place.
    kept: bool,
}

/// What became of an entry.
enum Entry {
    /// It was removed, or was gone already.
    Removed,
    /// It is left in place, for the reason given.
    Kept(String),
    /// A directory of the tree's device, opened to be emptied.
    Dir(OwnedFd, Stat),
}

/// What this crate's tests stand in for between two steps of a removal.
#[derive(Clone, Copy)]
pub(crate) struct Hooks<'a> {
    /// Whether to take the directory at a path for a mount, as though
    /// another device were mounted there; asked once the entry has been
    /// looked at, before it is opened.
    pub(crate) mounted: &'a dyn Fn(&Path) -> bool,
    /// Runs when the directory at a path could not be opened for want of
    /// permission, before its permission is given back.
    pub(crate) denied: &'a dyn Fn(&Path),
}

/// No hooks: a removal as `TestEnv` makes it.
const NONE: Hooks<'static> = Hooks {
    mounted: &|_| false,
    denied: &|_| {},
};

/// Removes the directory `root` and everything under it on its device, by
/// descriptor. Returns what is left and why, a line each; nothing when all
/// is gone, or when `root` was gone already.
pub(crate) fn remove_tree(root: &Path) -> Vec<String> {
    remove_tree_with(root, NONE)
}

/// The line on stderr for a removal of `root` that left `left`
/// ([`remove_tree`]); `None` when it left nothing. It lists the first ten
/// and counts the rest.
pub(crate) fn note(root: &Path, left: &[String]) -> Option<String> {
    if left.is_empty() {
        return None;
    }
    let listed = left[..left.len().min(LISTED)].join("; ");
    let more = match left.len().saturating_sub(LISTED) {
        0 => String::new(),
        more => format!("; and {more} more"),
    };
    Some(format!(
        "duscope-testkit: removing {}: left {listed}{more}",
        root.display()
    ))
}

/// [`remove_tree`], with this crate's tests' `hooks`.
pub(crate) fn remove_tree_with(root: &Path, hooks: Hooks<'_>) -> Vec<String> {
    let mut left = Vec::new();
    let (Some(above), Some(name)) = (root.parent(), root.file_name()) else {
        left.push(format!("{}: names no directory to remove", root.display()));
        return left;
    };
    let above = if above.as_os_str().is_empty() {
        Path::new(".")
    } else {
        above
    };
    let Ok(name) = CString::new(name.as_bytes()) else {
        left.push(format!("{}: a name with a NUL byte", root.display()));
        return left;
    };
    // Not part of the tree: reached as the caller names it, a link
    // followed if its last part is one.
    let opened = rustix::fs::open(
        above,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .and_then(|fd| rustix::fs::fstat(&fd).map(|stat| (fd, stat)));
    let (fd, stat) = match opened {
        Ok(opened) => opened,
        Err(e) => {
            left.push(format!("{}: {}", above.display(), io::Error::from(e)));
            return left;
        }
    };
    // The tree's device is that of `root` itself.
    let tree = match rustix::fs::statat(&fd, &name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(found) => found,
        Err(Errno::NOENT) => return left,
        Err(e) => {
            left.push(format!("{}: {}", root.display(), io::Error::from(e)));
            return left;
        }
    };
    // The bottom level is `root`'s parent, holding `root` alone: it is
    // climbed back to, never removed.
    let mut current = fd;
    let mut levels = vec![Level {
        path: above.to_owned(),
        name: CString::default(),
        stat,
        names: vec![name],
        kept: false,
    }];
    while let Some(level) = levels.last_mut() {
        if let Some(name) = level.names.pop() {
            let path = level.path.join(OsStr::from_bytes(name.to_bytes()));
            match entry(&current, &name, &path, &tree, hooks) {
                Entry::Removed => {}
                Entry::Kept(why) => {
                    left.push(why);
                    level.kept = true;
                }
                Entry::Dir(fd, stat) => match list(&fd) {
                    Ok(names) => {
                        levels.push(Level {
                            path,
                            name,
                            stat,
                            names,
                            kept: false,
                        });
                        current = fd;
                    }
                    Err(e) => {
                        left.push(format!("{}: {e}", path.display()));
                        level.kept = true;
                    }
                },
            }
            continue;
        }
        // Emptied, or as empty as it gets: climb to the parent, and remove
        // the directory from it.
        let Some(done) = levels.pop() else { break };
        let Some(parent) = levels.last_mut() else {
            break;
        };
        current = match climb(&current, &parent.stat) {
            Ok(fd) => fd,
            Err(e) => {
                left.push(format!(
                    "{}: {e}; what is left above it stays",
                    done.path.display()
                ));
                break;
            }
        };
        if done.kept {
            parent.kept = true;
            continue;
        }
        match rustix::fs::unlinkat(&current, &done.name, AtFlags::REMOVEDIR) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(e) => {
                left.push(format!("{}: {}", done.path.display(), io::Error::from(e)));
                parent.kept = true;
            }
        }
    }
    left
}

/// The flags every directory is opened with: to read, a directory alone,
/// never through a link.
fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// Removes the entry `name` of the directory `parent` (at `path`) when it is
/// not a directory; opens it to be emptied when it is one on the device of
/// `tree`, the root; keeps it otherwise, or when it cannot be.
fn entry(parent: &OwnedFd, name: &CStr, path: &Path, tree: &Stat, hooks: Hooks<'_>) -> Entry {
    let stat = match rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Entry::Removed,
        Err(e) => return Entry::Kept(format!("{}: {}", path.display(), io::Error::from(e))),
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        return match rustix::fs::unlinkat(parent, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Entry::Removed,
            Err(e) => Entry::Kept(format!("{}: {}", path.display(), io::Error::from(e))),
        };
    }
    if mktree::mount_point(stat.st_dev, tree.st_dev) || (hooks.mounted)(path) {
        return Entry::Kept(format!(
            "{}: on another device than the tree (a mount), left in place",
            path.display()
        ));
    }
    match open_dir(parent, name, path, &stat, hooks) {
        Ok(fd) => Entry::Dir(fd, stat),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Entry::Removed,
        Err(e) => Entry::Kept(format!("{}: {e}", path.display())),
    }
}

/// Opens the directory `name` of `parent` (at `path`), `seen` when it was
/// looked at, with the owner's read, write and search permission given back
/// first where it cannot be opened without them ([`give_back`]), and after
/// where it lacks one.
fn open_dir(
    parent: &OwnedFd,
    name: &CStr,
    path: &Path,
    seen: &Stat,
    hooks: Hooks<'_>,
) -> io::Result<OwnedFd> {
    let fd = match rustix::fs::openat(parent, name, dir_flags(), Mode::empty()) {
        Err(Errno::ACCESS) => {
            (hooks.denied)(path);
            give_back(parent, name, seen)?;
            rustix::fs::openat(parent, name, dir_flags(), Mode::empty())?
        }
        other => other?,
    };
    let now = rustix::fs::fstat(&fd)?;
    same(&now, seen)?;
    let mode = Mode::from_raw_mode(now.st_mode);
    if !mode.contains(Mode::RWXU) {
        rustix::fs::fchmod(&fd, mode | Mode::RWXU)?;
    }
    Ok(fd)
}

/// Whether `now` is the directory `seen` was: what is there otherwise is
/// not the tree's to change or remove.
fn same(now: &Stat, seen: &Stat) -> io::Result<()> {
    if (now.st_dev, now.st_ino) == (seen.st_dev, seen.st_ino) {
        Ok(())
    } else {
        Err(io::Error::other(
            "replaced since it was looked at, left in place",
        ))
    }
}

/// The owner's read, write and search permission given back to the
/// directory `name` of `parent`, which could not be opened without it, once
/// it is shown to be the directory `seen` was. A descriptor opened with
/// `O_PATH | O_NOFOLLOW` needs no permission on the directory and is never
/// a link's target; its `/proc/self/fd` entry is that directory, whatever
/// the name holds by the time it is changed.
#[cfg(target_os = "linux")]
fn give_back(parent: &OwnedFd, name: &CStr, seen: &Stat) -> io::Result<()> {
    let fd = rustix::fs::openat(
        parent,
        name,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    same(&rustix::fs::fstat(&fd)?, seen)?;
    let entry = format!("/proc/self/fd/{}", fd.as_raw_fd());
    match rustix::fs::chmod(
        entry.as_str(),
        Mode::from_raw_mode(seen.st_mode) | Mode::RWXU,
    ) {
        Ok(()) => Ok(()),
        Err(Errno::NOENT) => Err(io::Error::other(
            "no permission to open it, and no /proc to give it back through: left in place",
        )),
        Err(e) => Err(e.into()),
    }
}

/// The owner's read, write and search permission given back to the
/// directory `name` of `parent`, which could not be opened without it, once
/// it is shown to be the directory `seen` was, by a look a moment before a
/// change that does not follow a link.
#[cfg(not(target_os = "linux"))]
fn give_back(parent: &OwnedFd, name: &CStr, seen: &Stat) -> io::Result<()> {
    same(
        &rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?,
        seen,
    )?;
    let mode = Mode::from_raw_mode(seen.st_mode) | Mode::RWXU;
    rustix::fs::chmodat(parent, name, mode, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(())
}

/// The names in the open directory `dir`, but `.` and `..`.
fn list(dir: &OwnedFd) -> io::Result<Vec<CString>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(dir)? {
        let name = entry?.file_name().to_owned();
        if name.as_bytes() != b"." && name.as_bytes() != b".." {
            names.push(name);
        }
    }
    Ok(names)
}

/// The parent of the open directory `dir`, through its `..`, which must be
/// the directory `parent` describes.
fn climb(dir: &OwnedFd, parent: &Stat) -> io::Result<OwnedFd> {
    let fd = rustix::fs::openat(dir, c"..", dir_flags(), Mode::empty())?;
    let now = rustix::fs::fstat(&fd)?;
    if (now.st_dev, now.st_ino) == (parent.st_dev, parent.st_ino) {
        Ok(fd)
    } else {
        Err(io::Error::other(
            "moved out of its parent while it was removed",
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::{self, Permissions};
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};

    use rustix::fs::{Mode, OFlags};

    use super::{Hooks, NONE, note, remove_tree, remove_tree_with};
    use crate::TestEnv;

    /// A directory holding a file, in a test environment of its own: what a
    /// link in the tree removed leads to, which must stay as it is.
    fn elsewhere(env: &TestEnv) -> PathBuf {
        let kept = env.tmp_dir().join("kept");
        fs::create_dir(&kept).unwrap();
        fs::write(kept.join("file"), b"kept").unwrap();
        kept
    }

    /// The mode bits of what is at `path`, without following a link.
    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    /// Makes the directory `name` in `dir` and opens it, by descriptor: no
    /// path reaches the bottom of a tree past `PATH_MAX`.
    fn down(dir: &OwnedFd, name: &str) -> OwnedFd {
        rustix::fs::mkdirat(dir, name, Mode::from_raw_mode(0o755)).unwrap();
        rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap()
    }

    /// A tree deeper than `PATH_MAX` in the test's directory, as the
    /// scanner's test of one leaves it: 24 levels of 200-byte names (4,800
    /// bytes, past Linux's 4,096 and macOS's 1,024), then 600 of one byte,
    /// one taken back to mode 000 halfway and its parent to 0500, and a file
    /// and a link at the bottom, to a directory elsewhere. Dropping the
    /// environment removes it whole, and leaves what the link leads to.
    #[test]
    fn p5_test_05_a_tree_deeper_than_path_max_goes_with_its_environment() {
        let other = TestEnv::new();
        let kept = elsewhere(&other);
        let env = TestEnv::new();
        let root = env.root().to_owned();
        let deep = env.tmp_dir().join("deep");
        fs::create_dir(&deep).unwrap();
        let mut dir = rustix::fs::open(
            deep.as_path(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        let long = "d".repeat(200);
        for level in 0..624 {
            let name = if level < 24 { long.as_str() } else { "e" };
            dir = down(&dir, name);
            if level == 300 {
                let held = down(&dir, "h");
                let locked = down(&held, "l");
                rustix::fs::mkdirat(&locked, "inner", Mode::RWXU).unwrap();
                rustix::fs::fchmod(&locked, Mode::empty()).unwrap();
                rustix::fs::fchmod(&held, Mode::from_raw_mode(0o500)).unwrap();
            }
        }
        let file = rustix::fs::openat(
            &dir,
            "bottom",
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o644),
        )
        .unwrap();
        drop(file);
        rustix::fs::symlinkat(kept.as_path(), &dir, "up").unwrap();
        drop(dir);
        drop(env);
        assert!(
            !root.exists(),
            "{} survived its environment",
            root.display()
        );
        assert_eq!(fs::read(kept.join("file")).unwrap(), b"kept");
    }

    /// A link to a directory elsewhere and one to a file, in the test's
    /// directory: each is removed as a link, and what they lead to stays.
    #[test]
    fn p5_test_05_a_link_is_removed_and_never_followed() {
        let other = TestEnv::new();
        let kept = elsewhere(&other);
        let env = TestEnv::new();
        let root = env.root().to_owned();
        symlink(&kept, env.tmp_dir().join("to-dir")).unwrap();
        symlink(kept.join("file"), env.tmp_dir().join("to-file")).unwrap();
        // A link as the last part of a directory's way: never opened.
        symlink(&kept, env.home().join("dir-link")).unwrap();
        drop(env);
        assert!(
            !root.exists(),
            "{} survived its environment",
            root.display()
        );
        assert_eq!(fs::read(kept.join("file")).unwrap(), b"kept");
    }

    /// A directory on another device in the test's directory (here one the
    /// removal is told to take for a mount): it stays with what it holds,
    /// and so do the directories that lead to it; everything else goes, and
    /// the line for stderr names the directory left and why.
    #[test]
    fn p5_test_05_a_mount_is_left_with_the_way_to_it_and_named() {
        let env = TestEnv::new();
        let root = env.tmp_dir().join("tree");
        let mount = root.join("tmp/mnt");
        fs::create_dir_all(&mount).unwrap();
        fs::write(mount.join("inside"), b"inside").unwrap();
        fs::write(root.join("tmp/beside"), b"beside").unwrap();
        fs::create_dir_all(root.join("home/locked/inner")).unwrap();
        fs::set_permissions(root.join("home/locked"), Permissions::from_mode(0o000)).unwrap();
        let left = remove_tree_with(
            &root,
            Hooks {
                mounted: &|path: &Path| path == mount,
                ..NONE
            },
        );
        assert_eq!(
            left,
            [format!(
                "{}: on another device than the tree (a mount), left in place",
                mount.display()
            )]
        );
        let names = |dir: &Path| -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(&root), ["tmp"]);
        assert_eq!(names(&root.join("tmp")), ["mnt"]);
        assert_eq!(fs::read(mount.join("inside")).unwrap(), b"inside");
        let line = note(&root, &left).unwrap();
        assert!(
            line.starts_with(&format!(
                "duscope-testkit: removing {}: left ",
                root.display()
            )),
            "{line}"
        );
        assert!(line.contains(&mount.display().to_string()), "{line}");
        assert_eq!(remove_tree(&root), Vec::<String>::new());
        assert!(!root.exists());
        assert_eq!(note(&root, &[]), None);
    }

    /// A directory a test locked (mode 000), replaced at the moment the
    /// removal finds it cannot open it: by a link to a directory elsewhere,
    /// or by another locked directory. Neither what the link leads to nor
    /// the other directory gets a permission back, and each is named as
    /// left.
    #[test]
    fn p5_test_05_a_permission_is_given_back_only_to_the_directory_looked_at() {
        let other = TestEnv::new();
        let kept = elsewhere(&other);
        fs::set_permissions(&kept, Permissions::from_mode(0o751)).unwrap();
        let env = TestEnv::new();
        for swap in ["link", "directory"] {
            let root = env.tmp_dir().join(format!("tree-{swap}"));
            let locked = root.join("locked");
            fs::create_dir_all(locked.join("inner")).unwrap();
            fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();
            if fs::read_dir(&locked).is_ok() {
                // Privileged: a mode stops nothing, and no permission is
                // given back.
                eprintln!("skipped: a directory of mode 000 opens for this user");
                return;
            }
            // Moved aside within its parent: a locked directory cannot be
            // moved to another, whose `..` it would have to change.
            let aside = root.join("aside");
            let swapped = Cell::new(false);
            let denied = |path: &Path| {
                if path == locked && !swapped.replace(true) {
                    // macOS 15 refuses to rename a directory of mode 000
                    // (EACCES), even within its parent: it is unlocked for
                    // the move and locked again, as the removal found it.
                    fs::set_permissions(&locked, Permissions::from_mode(0o700)).unwrap();
                    fs::rename(&locked, &aside).unwrap();
                    fs::set_permissions(&aside, Permissions::from_mode(0o000)).unwrap();
                    if swap == "link" {
                        symlink(&kept, &locked).unwrap();
                    } else {
                        fs::create_dir_all(locked.join("inner")).unwrap();
                        fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();
                    }
                }
            };
            let left = remove_tree_with(
                &root,
                Hooks {
                    denied: &denied,
                    ..NONE
                },
            );
            assert!(swapped.get(), "{swap}: the removal never found it locked");
            assert!(
                left.iter()
                    .any(|l| l.starts_with(&format!("{}: ", locked.display()))),
                "{swap}: {left:?}"
            );
            if swap == "link" {
                assert_eq!(mode(&kept), 0o751, "what the link leads to");
                assert_eq!(fs::read(kept.join("file")).unwrap(), b"kept");
            } else {
                assert_eq!(mode(&locked), 0o000, "the other directory");
            }
        }
    }

    /// A directory gone before its removal is nothing left.
    #[test]
    fn p5_test_05_a_directory_already_gone_leaves_nothing() {
        let env = TestEnv::new();
        assert_eq!(
            remove_tree(&env.tmp_dir().join("absent")),
            Vec::<String>::new()
        );
    }

    /// Past ten things left, the line lists ten and counts the rest.
    #[test]
    fn p5_test_05_a_long_list_of_what_is_left_is_cut_short() {
        let left: Vec<String> = (0..13).map(|i| format!("/t/{i}: why")).collect();
        let line = note(Path::new("/t"), &left).unwrap();
        assert!(line.ends_with("/t/9: why; and 3 more"), "{line}");
    }
}
