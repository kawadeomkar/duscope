//! Whether a directory the walk opened is the one its parent listed: the
//! check every open of a listed directory takes before the directory is
//! read ([`super::listed`]). The device and inode the listing read are
//! compared with the descriptor's; only where they differ does the check
//! read more of the descriptor, so a tree that has not changed pays one
//! `fstat` per directory, as before, on Linux and on macOS's Data volume.
//! On macOS's sealed System volume the device a listing reads (the volume's
//! own) is never `fstat`'s (the volume group's), so every directory there
//! takes a second read, `fgetattrlist` of the device and file id as a
//! listing reads them (about 400 to 500 ns, beside `fstat`'s 200 to 400).
//! Where they differ, the directory is still the one listed in three cases,
//! and in no other:
//!
//! - an automount point the walk enters: what is open is the root of the
//!   filesystem the open mounted on it, on another device (where the kernel
//!   does not say whether it is a mount's root, any other device at the
//!   point's one name);
//! - a mount's root, which the listing read without asking its filesystem
//!   (`AT_STATX_DONT_SYNC`) and the open made it answer: still the root of
//!   the mount listed, by the mount's id;
//! - a filesystem whose inode numbers are not stable, which can number a
//!   directory again when its inode leaves the kernel's cache: on the
//!   listed device, reached without following a link, and what its name
//!   leads to after the open; where the kernel gives a mount id (Linux 5.8
//!   on), a mount's root only where the listing read one, and on the mount
//!   listed where the listing read its id.

use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd as _, BorrowedFd};

/// What the listing read of a directory, which an open of it is checked
/// against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Listed {
    pub(super) dev: u64,
    pub(super) ino: u64,
    /// The id of the mount it is on, as the listing's `statx` gave it
    /// (Linux); 0 where none was given.
    pub(super) mnt_id: u64,
    /// Whether the listing read it as the root of a mount.
    pub(super) mount_root: bool,
    /// Whether it is an automount point the walk enters, whose open mounts
    /// the filesystem that is then read.
    pub(super) automount: bool,
}

/// How a directory was reached for its open.
#[derive(Debug, Clone, Copy)]
pub(super) enum Reached<'a> {
    /// By its name in the directory open on the descriptor, with no link
    /// followed.
    Name(BorrowedFd<'a>, &'a [u8]),
    /// By a path of more than one name, relative to the descriptor or from
    /// `/`, with no link followed in any component.
    Path(Option<BorrowedFd<'a>>, &'a [u8]),
    /// By a path whose links were followed: the root of a walk that does
    /// not hold it, as its caller spelled it.
    Followed,
}

/// Whether a directory open is the root of a mount, and the mount's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct MountOf {
    /// `None` where the kernel does not say (Linux before 5.8, whose
    /// `statx` marks no mount's root).
    pub(super) root: Option<bool>,
    /// As a listing reads it; `None` where the kernel gives none (Linux
    /// before 5.8, macOS).
    pub(super) id: Option<u64>,
}

/// What the check reads of an open directory. Each is read only when the
/// answers before it leave the question open.
pub(super) trait Facts {
    /// `fstat`'s device and inode.
    fn stat(&self) -> io::Result<(u64, u64)>;
    /// The device and inode as a listing reads them, where that is not what
    /// `fstat` gives: on macOS the volume's own device and the file id
    /// (`FSOPT_RETURN_REALDEV`). `None` where it is.
    fn as_listed(&self) -> io::Result<Option<(u64, u64)>>;
    /// Whether it is a mount's root, and which mount it is on.
    fn mount(&self) -> io::Result<MountOf>;
    /// Whether it is the root of a mount, where the kernel says: Linux's
    /// mark (5.8 on, as [`Facts::mount`] gives it), macOS's mount status of
    /// a volume's root. `None` where it does not.
    fn mount_root(&self) -> io::Result<Option<bool>>;
    /// The id of the mount it is on as the mount table lists it, where the
    /// kernel gives one: the id a listing that read its mount ids from the
    /// table has, where [`Facts::mount`] gives the kind no other mount is
    /// given (Linux 6.8 on).
    fn table_mount_id(&self) -> io::Result<Option<u64>>;
    /// Whether its filesystem's inode numbers are not stable.
    fn unstable(&self) -> bool;
    /// `fstat`'s device and inode of what its name leads to now, a final
    /// link not followed; `None` for a route that followed links.
    fn at_name(&self) -> io::Result<Option<(u64, u64)>>;
    /// Whether it was opened by its one name in its parent's descriptor
    /// ([`Reached::Name`]).
    fn by_one_name(&self) -> bool;
}

/// Whether the directory `facts` describes is the one `listed` was read
/// from.
pub(super) fn accepts(listed: &Listed, facts: &impl Facts) -> io::Result<bool> {
    let stat = facts.stat()?;
    if stat == (listed.dev, listed.ino) {
        return Ok(true);
    }
    let (dev, _) = match facts.as_listed()? {
        Some(ident) if ident == (listed.dev, listed.ino) => return Ok(true),
        Some(ident) => ident,
        None => stat,
    };
    if dev != listed.dev {
        // Another filesystem: the root of the one an automount point's open
        // mounted. An open that refuses a link (`O_NOFOLLOW` with
        // `O_DIRECTORY`) never holds one. Where the kernel does not say
        // whether the descriptor is a mount's root (Linux before 5.8), a
        // point opened by its one name with no link followed can hold
        // nothing on another device but what is mounted on it.
        if !listed.automount {
            return Ok(false);
        }
        return Ok(match facts.mount_root()? {
            Some(root) => root,
            None => facts.by_one_name(),
        });
    }
    if listed.mount_root && listed.mnt_id != 0 {
        // The root of the mount listed, which the listing read without
        // asking its filesystem: a FUSE filesystem's reads as
        // `FUSE_ROOT_ID` (1) until the kernel first asks the server for its
        // attributes, which the open does. From Linux 6.8 the id is never
        // given to another mount; from 5.8 to 6.7 it is the reusable one,
        // so a mount unmounted and another mounted on the same device and
        // given its id, between the listing and the open, passes too.
        let mount = facts.mount()?;
        if mount.root == Some(true) && mount.id == Some(listed.mnt_id) {
            return Ok(true);
        }
    }
    if facts.unstable() {
        // The listed device, a route that follows no link, and the name
        // still leading to what was opened: a directory moved in at the
        // name from elsewhere on the volume between the listing and the
        // open is read; nothing through a link or on another volume is.
        // Where the kernel gives a mount id (Linux 5.8 on), a mount's root
        // only where the listing read one, and the mount listed where the
        // listing read its id (the fallback provider has none where it
        // could not read the mount table): a mount made at the name, or in
        // a listed mount's place, after the listing is not read.
        let mount = facts.mount()?;
        if let Some(id) = mount.id {
            if mount.root != Some(false) && !listed.mount_root {
                return Ok(false);
            }
            if listed.mnt_id != 0
                && id != listed.mnt_id
                && facts.table_mount_id()? != Some(listed.mnt_id)
            {
                return Ok(false);
            }
        }
        return match facts.at_name() {
            Ok(at_name) => Ok(at_name == Some(stat)),
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => Ok(false),
            Err(e) => Err(e),
        };
    }
    Ok(false)
}

/// The facts of the directory open on `fd`, reached by `reached`, read from
/// the system.
pub(super) struct Opened<'a> {
    pub(super) fd: BorrowedFd<'a>,
    pub(super) reached: Reached<'a>,
}

impl Facts for Opened<'_> {
    fn stat(&self) -> io::Result<(u64, u64)> {
        super::unlink::fd_ident(self.fd)
    }

    fn as_listed(&self) -> io::Result<Option<(u64, u64)>> {
        #[cfg(target_os = "macos")]
        return super::super::macos::ident::of_fd(self.fd);
        #[cfg(not(target_os = "macos"))]
        Ok(None)
    }

    fn mount(&self) -> io::Result<MountOf> {
        #[cfg(target_os = "linux")]
        return super::super::linux::ident::mount_of(self.fd)
            .map(|(root, id)| MountOf { root, id });
        // The macOS provider reads no mount id and marks no mount's root, so
        // the rules that ask (a listed mount's root, the mount of an
        // unstable filesystem's directory) have nothing to compare there.
        #[cfg(not(target_os = "linux"))]
        Ok(MountOf::default())
    }

    fn mount_root(&self) -> io::Result<Option<bool>> {
        #[cfg(target_os = "linux")]
        return super::super::linux::ident::mount_of(self.fd).map(|(root, _)| root);
        #[cfg(target_os = "macos")]
        return super::super::macos::ident::volume_root(self.fd);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Ok(None)
    }

    fn table_mount_id(&self) -> io::Result<Option<u64>> {
        #[cfg(target_os = "linux")]
        return super::super::linux::ident::table_mount_id(self.fd);
        #[cfg(not(target_os = "linux"))]
        Ok(None)
    }

    fn unstable(&self) -> bool {
        #[cfg(target_os = "linux")]
        return super::super::linux::ident::unstable(self.fd);
        #[cfg(target_os = "macos")]
        return super::super::macos::ident::unstable(self.fd);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        false
    }

    fn at_name(&self) -> io::Result<Option<(u64, u64)>> {
        match self.reached {
            Reached::Name(parent, name) => stat_at(Some(parent), name).map(Some),
            Reached::Path(from, path) => stat_at(from, path).map(Some),
            Reached::Followed => Ok(None),
        }
    }

    fn by_one_name(&self) -> bool {
        matches!(self.reached, Reached::Name(..))
    }
}

/// `fstat`'s device and inode of `path`, relative to `from` or from `/`, a
/// final link not followed (on Linux an automount point not triggered).
fn stat_at(from: Option<BorrowedFd<'_>>, path: &[u8]) -> io::Result<(u64, u64)> {
    let dir = from.map_or(libc::AT_FDCWD, |fd| fd.as_raw_fd());
    super::with_c_name(path, |c_path| {
        let mut stat = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `dir` is open for the borrow or is AT_FDCWD, `c_path` is
        // NUL-terminated, and `stat` is writable for one `struct stat`.
        super::retry(|| unsafe {
            libc::fstatat(dir, c_path.as_ptr(), stat.as_mut_ptr(), super::STAT_FLAGS)
        })?;
        // SAFETY: fstatat succeeded, so it filled the struct.
        let stat = unsafe { stat.assume_init() };
        Ok((dev_of(stat.st_dev), stat.st_ino))
    })
}

/// A `dev_t` as `fstat`'s reader in [`super::unlink`] reports it: macOS's
/// signed 32-bit value, sign-extended.
#[cfg(target_os = "macos")]
fn dev_of(dev: libc::dev_t) -> u64 {
    i64::from(dev).cast_unsigned()
}

#[cfg(not(target_os = "macos"))]
fn dev_of(dev: libc::dev_t) -> u64 {
    dev
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io;

    use super::{Facts, Listed, MountOf, accepts};

    /// A directory's facts as a test gives them, with a count of what the
    /// check asked.
    #[derive(Default)]
    struct Given {
        stat: (u64, u64),
        as_listed: Option<(u64, u64)>,
        mount: MountOf,
        unstable: bool,
        /// `None` for a route that followed links; `Err` with an errno.
        at_name: Option<Result<(u64, u64), i32>>,
        /// Opened by a path of more than one name, not by its one name.
        by_path: bool,
        table_id: Option<u64>,
        asked: Cell<u32>,
    }

    impl Given {
        fn ask(&self) {
            self.asked.set(self.asked.get() + 1);
        }
    }

    impl Facts for Given {
        fn stat(&self) -> io::Result<(u64, u64)> {
            Ok(self.stat)
        }
        fn as_listed(&self) -> io::Result<Option<(u64, u64)>> {
            Ok(self.as_listed)
        }
        fn mount(&self) -> io::Result<MountOf> {
            self.ask();
            Ok(self.mount)
        }
        fn mount_root(&self) -> io::Result<Option<bool>> {
            self.ask();
            Ok(self.mount.root)
        }
        fn table_mount_id(&self) -> io::Result<Option<u64>> {
            self.ask();
            Ok(self.table_id)
        }
        fn unstable(&self) -> bool {
            self.ask();
            self.unstable
        }
        fn at_name(&self) -> io::Result<Option<(u64, u64)>> {
            self.ask();
            self.at_name
                .map(|at| at.map_err(io::Error::from_raw_os_error))
                .transpose()
        }
        fn by_one_name(&self) -> bool {
            !self.by_path
        }
    }

    const LISTED: Listed = Listed {
        dev: 64,
        ino: 100,
        mnt_id: 0,
        mount_root: false,
        automount: false,
    };

    fn check(listed: &Listed, given: &Given) -> bool {
        accepts(listed, given).unwrap()
    }

    #[test]
    fn p5_sec_12_a_directory_with_its_listed_device_and_inode_is_read_without_asking_more() {
        let given = Given {
            stat: (64, 100),
            unstable: true,
            ..Given::default()
        };
        assert!(check(&LISTED, &given));
        assert_eq!(given.asked.get(), 0, "nothing more is read");
        // macOS: the device and inode as the listing reads them, where
        // `fstat` gives another (the Data volume's root).
        let given = Given {
            stat: (64, 1_152_921_500_311_879_682),
            as_listed: Some((64, 100)),
            ..Given::default()
        };
        assert!(check(&LISTED, &given));
        // Neither matches: another directory.
        let given = Given {
            stat: (64, 101),
            as_listed: Some((65, 101)),
            ..Given::default()
        };
        assert!(!check(&LISTED, &given));
    }

    #[test]
    fn p5_sec_12_another_inode_on_a_filesystem_whose_numbers_are_unstable_is_read_by_its_name() {
        // FAT, exFAT, FUSE, an overlay without xino: the listed device, a
        // route that follows no link, and the name leading to what was
        // opened.
        let given = Given {
            stat: (64, 7),
            unstable: true,
            at_name: Some(Ok((64, 7))),
            ..Given::default()
        };
        assert!(check(&LISTED, &given));
    }

    /// A filesystem whose inode numbers are not stable (FAT, exFAT, FUSE,
    /// an overlay without `xino=on`): a directory listed as a plain
    /// directory of mount 5. After the listing another directory of the
    /// same volume is bind-mounted on it: the descriptor is on the listed
    /// device, is the root of mount 9, and the name leads to it.
    /// SECURITY.md: "A directory something is mounted on after its parent
    /// was listed is not read ... `-x` or not."
    #[test]
    fn p5_sec_12_a_mount_made_on_a_listed_directory_of_an_unstable_filesystem_is_not_read() {
        let listed = Listed {
            dev: 64,
            ino: 100,
            mnt_id: 5,
            mount_root: false,
            automount: false,
        };
        let bound = Given {
            stat: (64, 7),
            mount: MountOf {
                root: Some(true),
                id: Some(9),
            },
            unstable: true,
            at_name: Some(Ok((64, 7))),
            ..Given::default()
        };
        assert!(
            !accepts(&listed, &bound).unwrap(),
            "the root of another mount, made on the listed directory after its listing, is read as \
             the directory listed"
        );
    }

    /// The listed mount's root: a mount the walk decided to enter, unmounted
    /// after its listing, and another directory of the same volume mounted
    /// in its place (another mount id). The rule for a mount's root refuses
    /// it, and so does the rule for unstable numbers.
    #[test]
    fn p5_sec_12_another_mount_put_in_a_listed_mounts_place_on_an_unstable_filesystem_is_not_read()
    {
        let listed = Listed {
            dev: 64,
            ino: 1,
            mnt_id: 42,
            mount_root: true,
            automount: false,
        };
        let other = Given {
            stat: (64, 9),
            mount: MountOf {
                root: Some(true),
                id: Some(43),
            },
            unstable: true,
            at_name: Some(Ok((64, 9))),
            ..Given::default()
        };
        assert!(
            !accepts(&listed, &other).unwrap(),
            "the root of mount 43 is read as the root of mount 42, which was listed"
        );
    }

    #[test]
    fn p5_sec_12_on_an_unstable_filesystem_a_directory_is_read_on_the_mount_listed() {
        let listed = Listed {
            mnt_id: 5,
            ..LISTED
        };
        let on = |mount, table_id| Given {
            stat: (64, 7),
            mount,
            unstable: true,
            at_name: Some(Ok((64, 7))),
            table_id,
            ..Given::default()
        };
        let plain = |id| MountOf {
            root: Some(false),
            id: Some(id),
        };
        // Moved in from elsewhere on the volume: on the mount listed.
        assert!(check(&listed, &on(plain(5), None)));
        // A listing that read its ids from the mount table, where the
        // descriptor's is the kind no other mount is given.
        assert!(check(&listed, &on(plain(1 << 32), Some(5))));
        // On another mount of the same volume, by either kind.
        assert!(!check(&listed, &on(plain(9), None)));
        assert!(!check(&listed, &on(plain(1 << 32), Some(9))));
        // The root of the mount listed, where the listing read a plain
        // directory.
        let root = MountOf {
            root: Some(true),
            id: Some(5),
        };
        assert!(!check(&listed, &on(root, None)));
        // Where the kernel gives no mount id (Linux before 5.8, macOS), the
        // device, the route and the name decide, as they did.
        assert!(check(&listed, &on(MountOf::default(), None)));
        let unsaid = MountOf {
            root: Some(true),
            id: None,
        };
        assert!(check(&listed, &on(unsaid, None)));
        // A listing that read no mount id: the mount is not compared, and a
        // mount's root is still read only where the listing read one.
        let unlisted = Listed {
            mnt_id: 0,
            ..listed
        };
        assert!(check(&unlisted, &on(plain(9), Some(9))));
        assert!(!check(&unlisted, &on(root, Some(5))));
    }

    /// A listing that read no mount id (0): the fallback provider where the
    /// mount table could not be read. The descriptor's kernel gives one, of
    /// the kind no other mount is given, so there is nothing to compare it
    /// with: the device, the route and the name decide.
    #[test]
    fn p5_sec_12_a_listing_that_read_no_mount_id_leaves_the_device_the_route_and_the_name_to_decide()
     {
        /// Ids of the kind no other mount is given (Linux 6.8) start above
        /// every reusable one.
        const UNIQUE: u64 = 1 << 31;
        let listed = Listed {
            dev: 64,
            ino: 100,
            mnt_id: 0,
            mount_root: false,
            automount: false,
        };
        let given = Given {
            stat: (64, 7),
            mount: MountOf {
                root: Some(false),
                id: Some(UNIQUE + 7),
            },
            table_id: Some(41),
            unstable: true,
            at_name: Some(Ok((64, 7))),
            ..Given::default()
        };
        assert!(
            accepts(&listed, &given).unwrap(),
            "a directory numbered again is vanished because its listing had no mount id to compare"
        );
    }

    #[test]
    fn p5_sec_12_another_inode_on_a_filesystem_whose_numbers_are_stable_is_vanished() {
        // ext4, XFS, btrfs, ZFS, tmpfs, NFS, APFS: the full check.
        let given = Given {
            stat: (64, 7),
            unstable: false,
            at_name: Some(Ok((64, 7))),
            ..Given::default()
        };
        assert!(!check(&LISTED, &given));
    }

    #[test]
    fn p5_sec_12_another_device_on_a_filesystem_whose_numbers_are_unstable_is_vanished() {
        // A filesystem mounted at the name since the listing, or a
        // directory of another volume: never read under the weaker check.
        let given = Given {
            stat: (65, 100),
            unstable: true,
            at_name: Some(Ok((65, 100))),
            mount: MountOf {
                root: Some(true),
                id: Some(9),
            },
            ..Given::default()
        };
        assert!(!check(&LISTED, &given));
    }

    #[test]
    fn p5_sec_12_a_name_that_leads_elsewhere_after_the_open_is_vanished() {
        let unstable = |at_name| Given {
            stat: (64, 7),
            unstable: true,
            at_name,
            ..Given::default()
        };
        // Something else at the name now, or nothing.
        assert!(!check(&LISTED, &unstable(Some(Ok((64, 8))))));
        assert!(!check(&LISTED, &unstable(Some(Err(libc::ENOENT)))));
        // A route that followed links (the root of a walk that does not
        // hold it) has no name to ask.
        assert!(!check(&LISTED, &unstable(None)));
        // Any other error is the open's.
        let given = unstable(Some(Err(libc::EIO)));
        assert!(accepts(&LISTED, &given).is_err());
    }

    /// The root of a mount, listed with its mount's id, as the listing reads
    /// a FUSE mount's root before its server has been asked.
    const MOUNT_ROOT: Listed = Listed {
        dev: 64,
        ino: 1,
        mnt_id: 42,
        mount_root: true,
        automount: false,
    };

    #[test]
    fn p5_sec_12_a_mount_root_read_again_by_its_filesystem_is_the_root_of_the_same_mount() {
        // The rule for filesystems whose numbers are unstable is off
        // (`unstable: false`): this one alone decides.
        let root = |stat, mount| Given {
            stat,
            mount,
            unstable: false,
            ..Given::default()
        };
        let same = MountOf {
            root: Some(true),
            id: Some(42),
        };
        // The same mount's root, now with the number its server gives.
        assert!(check(&MOUNT_ROOT, &root((64, 5), same)));
        // Another mount's root on the same device.
        let other = MountOf {
            root: Some(true),
            id: Some(43),
        };
        assert!(!check(&MOUNT_ROOT, &root((64, 5), other)));
        // Another device.
        assert!(!check(&MOUNT_ROOT, &root((65, 5), same)));
        // Not a mount's root: a directory moved to the mount point.
        let below = MountOf {
            root: Some(false),
            id: Some(42),
        };
        assert!(!check(&MOUNT_ROOT, &root((64, 5), below)));
        // A kernel that gives no id (before 5.8) leaves it to the rule for
        // filesystems whose numbers are unstable.
        let no_id = MountOf {
            root: None,
            id: None,
        };
        assert!(!check(&MOUNT_ROOT, &root((64, 5), no_id)));
        // A directory not listed as a mount's root takes no part.
        let plain = Listed {
            mount_root: false,
            ..MOUNT_ROOT
        };
        assert!(!check(&plain, &root((64, 5), same)));
    }

    #[test]
    fn p5_sec_12_an_automount_point_entered_reads_the_root_of_what_its_open_mounted() {
        let automount = Listed {
            automount: true,
            ..LISTED
        };
        let mounted = |root, by_path| Given {
            stat: (70, 2),
            mount: MountOf { root, id: Some(9) },
            by_path,
            ..Given::default()
        };
        assert!(check(&automount, &mounted(Some(true), false)));
        assert!(check(&automount, &mounted(Some(true), true)));
        // A kernel that marks a mount's root, and this is none: not what
        // the open mounted.
        assert!(!check(&automount, &mounted(Some(false), false)));
        // A kernel that does not say (Linux before 5.8): opened by its one
        // name, another device there is what the open mounted; reached by
        // a path of more than one name, it could be a mount on the way.
        assert!(check(&automount, &mounted(None, false)));
        assert!(!check(&automount, &mounted(None, true)));
        // A point the walk does not enter as one is vanished.
        assert!(!check(&LISTED, &mounted(Some(true), false)));
        assert!(!check(&LISTED, &mounted(None, false)));
    }

    /// macOS: a key of an autofs map the walk enters (`--include-network`),
    /// `auto_home`'s or `-hosts`'s, opened by its one name: its open mounts
    /// a volume, and the descriptor is that volume's root, on another
    /// device (by `fstat` and as a listing reads it). macOS gives no mount
    /// id; its mount status says whether it is a volume's root.
    #[test]
    fn p5_sec_12_an_autofs_key_entered_on_macos_reads_the_root_of_the_volume_it_mounted() {
        let key = Listed {
            dev: 0x3000_0003,
            ino: 20,
            mnt_id: 0x3000_0003,
            mount_root: false,
            automount: true,
        };
        let opened = |root, by_path| Given {
            stat: (0x3000_0004, 2),
            as_listed: Some((0x3000_0004, 2)),
            mount: MountOf { root, id: None },
            by_path,
            ..Given::default()
        };
        assert!(check(&key, &opened(Some(true), false)));
        // Not a volume's root: a directory of another volume, not what the
        // open mounted.
        assert!(!check(&key, &opened(Some(false), false)));
        assert!(!check(&key, &opened(Some(false), true)));
        // Listed anywhere but on an autofs mount the walk enters: another
        // volume's root is vanished.
        assert!(!check(&LISTED, &opened(Some(true), false)));
        let elsewhere = Listed {
            automount: false,
            ..key
        };
        assert!(!check(&elsewhere, &opened(Some(true), false)));
        // On the listed device with another number, on a volume whose
        // numbers are stable: another directory.
        let renumbered = Given {
            stat: (0x3000_0003, 21),
            as_listed: Some((0x3000_0003, 21)),
            mount: MountOf {
                root: Some(true),
                id: None,
            },
            ..Given::default()
        };
        assert!(!check(&key, &renumbered));
    }

    /// An automount point the walk enters (`--include-network`, no `-x`):
    /// an NFS submount, debugfs's `tracing`. Opening it mounts its
    /// filesystem, and what is open is that filesystem's root, on another
    /// device. On Linux 5.4 to 5.7 `statx` has no `STATX_ATTR_MOUNT_ROOT`
    /// and no mount id (both came with 5.8), so the descriptor's facts say
    /// neither.
    #[test]
    fn p5_sec_12_an_automount_point_entered_is_read_on_a_kernel_that_marks_no_mount_root() {
        let listed = Listed {
            dev: 64,
            ino: 100,
            mnt_id: 0,
            mount_root: false,
            automount: true,
        };
        let before_5_8 = Given {
            stat: (70, 2),
            mount: MountOf {
                root: None,
                id: None,
            },
            ..Given::default()
        };
        assert!(
            accepts(&listed, &before_5_8).unwrap(),
            "what the open of an automount point mounted is recorded vanished where statx marks no \
             mount root (Linux before 5.8)"
        );
    }
}
