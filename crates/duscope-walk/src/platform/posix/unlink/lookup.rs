//! A path walked one name at a time through descriptors, by a reader that
//! decides at each name whether to go on (P5-SEC-08): what a name in a
//! [`CheckedDir`] is, without following it; where a symbolic link there
//! leads, read and not followed; and the way back up, through the directory
//! the walk came by.
//!
//! The MCP server's check of a client's path walks it this way, so that it
//! looks at nothing below a directory it has not admitted: every look is at
//! a name directly in a directory the walk holds open.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use super::{CheckedDir, ON_THE_WAY, classify, fd_ident, one_name, open_at, stat_fd};
use crate::{Kind, RemoveError};

impl CheckedDir {
    /// The most symbolic links the system follows in resolving one path, and
    /// so the most a walk of one follows: `MAXSYMLINKS`, 32 on macOS.
    #[cfg(target_os = "macos")]
    pub const LINK_LIMIT: usize = 32;

    /// The most symbolic links the system follows in resolving one path, and
    /// so the most a walk of one follows: 40 on Linux.
    #[cfg(not(target_os = "macos"))]
    pub const LINK_LIMIT: usize = 40;

    /// What `name` in this directory is, read through its descriptor without
    /// following a link, and the name as the volume stores it: on macOS, whose volumes may compare names without
    /// their case or Unicode form, the name the directory holds
    /// (`getattrlistat`'s `ATTR_CMN_NAME`), as `realpath` spells each part
    /// of a path there; on Linux, whose `realpath` keeps the names it is
    /// given, `name`.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] when `name` is not one name in the
    /// directory; otherwise the read's, [`io::ErrorKind::NotFound`] for an
    /// entry that is not there.
    pub fn lookup(&self, name: &OsStr) -> io::Result<(Kind, OsString)> {
        if !one_name(name.as_bytes()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not one name in the directory",
            ));
        }
        stored(self, name)
    }

    /// Where the symbolic link `name` in this directory leads, read through
    /// the directory's descriptor (`readlinkat`), never followed.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] when `name` is not one name in the
    /// directory, or is not a symbolic link; otherwise the read's.
    pub fn read_link(&self, name: &OsStr) -> io::Result<PathBuf> {
        if !one_name(name.as_bytes()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not one name in the directory",
            ));
        }
        super::super::with_c_name(name.as_bytes(), |c_name| {
            let mut buf: Vec<u8> = Vec::with_capacity(4097);
            loop {
                // SAFETY: the descriptor is open for the borrow, `c_name` is
                // NUL-terminated, and `buf` is writable for its capacity;
                // readlinkat writes at most that many bytes and no NUL.
                let read = unsafe {
                    libc::readlinkat(
                        self.fd.as_raw_fd(),
                        c_name.as_ptr(),
                        buf.as_mut_ptr().cast(),
                        buf.capacity(),
                    )
                };
                let Ok(read) = usize::try_from(read) else {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                };
                if read < buf.capacity() {
                    // SAFETY: readlinkat wrote `read` bytes, within capacity.
                    unsafe { buf.set_len(read) };
                    return Ok(PathBuf::from(OsString::from_vec(buf)));
                }
                // It may have been cut short: read it again, with room.
                buf.reserve(buf.capacity() + 1);
            }
        })
    }

    /// The directory above this one, opened through this one's descriptor
    /// (`..`) as [`CheckedDir::open`] opens each directory on the way. Where
    /// this one has been moved since it was opened, that is the directory it
    /// lies in now: a walk that goes back up compares it with the one it
    /// came by ([`CheckedDir::ident`]).
    ///
    /// # Errors
    ///
    /// As [`CheckedDir::open_dir`].
    pub fn open_parent(&self) -> Result<CheckedDir, RemoveError> {
        let path = self.path.parent().unwrap_or(&self.path).to_owned();
        let fd =
            open_at(self.fd.as_fd(), b"..", &path, ON_THE_WAY).map_err(|e| classify(e, &path))?;
        let dev = stat_fd(fd.as_fd())
            .map_err(|source| RemoveError::Io {
                path: path.clone(),
                source,
            })?
            .dev;
        Ok(CheckedDir { fd, path, dev })
    }

    /// The device and inode of this directory, read through its descriptor,
    /// the device as [`CheckedDir::stat`] reports it.
    ///
    /// # Errors
    ///
    /// The read's.
    pub fn ident(&self) -> io::Result<(u64, u64)> {
        fd_ident(self.fd.as_fd())
    }
}

/// [`CheckedDir::lookup`] on Linux: `fstatat`, and the name as given.
#[cfg(not(target_os = "macos"))]
fn stored(dir: &CheckedDir, name: &OsStr) -> io::Result<(Kind, OsString)> {
    super::super::with_c_name(name.as_bytes(), |c_name| {
        super::super::lstat_at(dir.fd.as_fd(), c_name)
    })
    .map(|stat| (super::kind_of(stat.st_mode), name.to_owned()))
}

/// [`CheckedDir::lookup`] on macOS: `getattrlistat` for the object's type
/// and its name, not following a final link; `fstatat` and the name as
/// given on a filesystem that cannot answer it.
#[cfg(target_os = "macos")]
fn stored(dir: &CheckedDir, name: &OsStr) -> io::Result<(Kind, OsString)> {
    /// `enum vtype` (`<sys/vnode.h>`): a directory, a symbolic link.
    const VDIR: u32 = 2;
    const VLNK: u32 = 5;
    /// The record's head: its length, the name's `attrreference_t` and the
    /// object's type.
    const HEAD: usize = 4 + 8 + 4;

    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_NAME | libc::ATTR_CMN_OBJTYPE,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    // A name is at most 255 UTF-16 units, 765 bytes of UTF-8, and its NUL.
    let mut record = [0u64; 128];
    let len = std::mem::size_of_val(&record);
    let read = super::super::with_c_name(name.as_bytes(), |c_name| {
        loop {
            // SAFETY: the descriptor is open for the borrow, `c_name` is
            // NUL-terminated, `attrs` is an initialised attrlist the kernel only
            // reads, and `record` is writable for `len` bytes and 8-byte
            // aligned.
            let rc = unsafe {
                libc::getattrlistat(
                    dir.fd.as_raw_fd(),
                    c_name.as_ptr(),
                    (&raw mut attrs).cast(),
                    record.as_mut_ptr().cast(),
                    len,
                    libc::c_ulong::from(libc::FSOPT_NOFOLLOW),
                )
            };
            if rc == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    });
    match read {
        Ok(()) => {}
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) => {
            return super::super::with_c_name(name.as_bytes(), |c_name| {
                super::super::lstat_at(dir.fd.as_fd(), c_name)
            })
            .map(|stat| (super::kind_of(u32::from(stat.st_mode)), name.to_owned()));
        }
        Err(e) => return Err(e),
    }
    let bytes: Vec<u8> = record.iter().flat_map(|word| word.to_ne_bytes()).collect();
    let word =
        |at: usize| u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let total = usize::try_from(word(0)).unwrap_or(0).min(len);
    let kind = match word(12) {
        VDIR => Kind::Dir,
        VLNK => Kind::Symlink,
        // Any other kind: what a walk needs is that it is neither.
        _ => Kind::File,
    };
    // `attr_dataoffset` is from the `attrreference_t` itself, at byte 4.
    let offset = i32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let length = usize::try_from(word(8)).unwrap_or(0);
    let start = usize::try_from(offset).ok().map(|offset| 4 + offset);
    let spelled = start
        .filter(|&start| total >= HEAD && length > 0 && start + length <= total)
        .map(|start| &bytes[start..start + length])
        .map(|name| name.strip_suffix(b"\0").unwrap_or(name))
        .filter(|stored| one_name(stored));
    Ok((
        kind,
        spelled.map_or_else(
            || name.to_owned(),
            |stored| OsStr::from_bytes(stored).to_owned(),
        ),
    ))
}

#[cfg(test)]
mod tests {
    //! P5-SEC-08: the reads a walk of a path makes, one name at a time.

    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use duscope_testkit::TestEnv;

    use super::*;

    fn opened(path: &Path) -> CheckedDir {
        CheckedDir::open(path).unwrap()
    }

    #[test]
    fn p5_sec_08_lookup_tells_a_link_from_a_directory_and_a_file_without_following() {
        let env = TestEnv::new();
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        fs::create_dir(base.join("dir")).unwrap();
        fs::write(base.join("file"), b"x").unwrap();
        symlink(base.join("dir"), base.join("to-dir")).unwrap();
        symlink("nowhere", base.join("dangling")).unwrap();
        let dir = opened(&base);
        let kind = |name: &str| dir.lookup(OsStr::new(name)).unwrap().0;
        assert_eq!(kind("dir"), Kind::Dir);
        assert_eq!(kind("file"), Kind::File);
        assert_eq!(kind("to-dir"), Kind::Symlink);
        assert_eq!(kind("dangling"), Kind::Symlink);
        let gone = dir.lookup(OsStr::new("gone")).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        for bad in ["", ".", "..", "a/b"] {
            let refused = dir.lookup(OsStr::new(bad)).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    #[test]
    fn p5_sec_08_lookup_spells_a_name_as_realpath_spells_it() {
        let env = TestEnv::new();
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        // NFD on the disk; asked for in NFC, and in another case.
        let nfd = "Cafe\u{301}";
        fs::create_dir(base.join(nfd)).unwrap();
        fs::create_dir(base.join("MixedCase")).unwrap();
        let dir = opened(&base);
        for (asked, stored) in [
            ("MixedCase", "MixedCase"),
            ("mixedcase", "MixedCase"),
            ("Caf\u{e9}", nfd),
        ] {
            let Ok((_, spelled)) = dir.lookup(OsStr::new(asked)) else {
                // A volume that tells these names apart has none of them.
                assert!(fs::symlink_metadata(base.join(asked)).is_err(), "{asked}");
                continue;
            };
            // What realpath gives, and so what a root canonicalised gives.
            let real = fs::canonicalize(base.join(asked)).unwrap();
            assert_eq!(base.join(&spelled), real, "{asked}");
            if cfg!(target_os = "macos") {
                assert_eq!(spelled, OsStr::new(stored), "{asked}");
            } else {
                assert_eq!(spelled, OsStr::new(asked), "{asked}");
            }
        }
    }

    #[test]
    fn p5_sec_08_read_link_reads_a_link_and_never_follows_it() {
        let env = TestEnv::new();
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        let long = "a/".repeat(1500) + "end";
        symlink("../x/./y", base.join("short")).unwrap();
        symlink(&long, base.join("long")).unwrap_or_else(|_| {
            // macOS keeps a link's target under 1,024 bytes.
            symlink(&long[long.len() - 1000..], base.join("long")).unwrap();
        });
        fs::write(base.join("file"), b"x").unwrap();
        let dir = opened(&base);
        assert_eq!(
            dir.read_link(OsStr::new("short")).unwrap(),
            Path::new("../x/./y")
        );
        assert_eq!(
            dir.read_link(OsStr::new("long")).unwrap(),
            fs::read_link(base.join("long")).unwrap()
        );
        let file = dir.read_link(OsStr::new("file")).unwrap_err();
        assert_eq!(file.kind(), io::ErrorKind::InvalidInput);
        let gone = dir.read_link(OsStr::new("gone")).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn p5_sec_08_open_parent_reaches_the_directory_a_moved_one_now_lies_in() {
        let env = TestEnv::new();
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        fs::create_dir_all(base.join("a/b")).unwrap();
        fs::create_dir(base.join("elsewhere")).unwrap();
        let a = opened(&base.join("a"));
        let b = a.open_dir(OsStr::new("b")).unwrap().unwrap();
        assert_eq!(
            b.open_parent().unwrap().ident().unwrap(),
            a.ident().unwrap()
        );
        assert_eq!(b.open_parent().unwrap().path(), base.join("a"));
        // `b` moved: its `..` is where it lies now, which the walk compares.
        fs::rename(base.join("a/b"), base.join("elsewhere/b")).unwrap();
        assert_eq!(
            b.open_parent().unwrap().ident().unwrap(),
            opened(&base.join("elsewhere")).ident().unwrap()
        );
        // `/` is its own parent.
        let root = opened(Path::new("/"));
        assert_eq!(
            root.open_parent().unwrap().ident().unwrap(),
            root.ident().unwrap()
        );
    }

    #[test]
    fn p5_sec_08_the_link_limit_is_the_systems() {
        let env = TestEnv::new();
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        fs::create_dir(base.join("end")).unwrap();
        // A chain of `n` links, `c1` to `cn`, the last to `end`.
        let chain = |n: usize| {
            for i in 1..=n {
                let link = base.join(format!("c{i}"));
                let _ = fs::remove_file(&link);
                let next = if i == n {
                    "end".to_owned()
                } else {
                    format!("c{}", i + 1)
                };
                symlink(next, link).unwrap();
            }
            // `stat`, which the kernel resolves (macOS's `realpath` counts
            // one more).
            fs::metadata(base.join("c1"))
        };
        assert!(chain(CheckedDir::LINK_LIMIT).unwrap().is_dir());
        assert!(chain(CheckedDir::LINK_LIMIT + 1).is_err());
    }
}
