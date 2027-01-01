//! The volume holding a path, from `statfs(2)` and `pathconf(2)`, and the
//! platform matrix's class of its filesystem type; whether a walk reaches a
//! directory of the Data volume, which has two paths; and what the privacy
//! protections let this process read of the home on it: the Full Disk
//! Access probe, and the app a grant belongs to.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::fd::BorrowedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt as _};
use std::path::{Component, Path, PathBuf};

use super::{DATA_MOUNT, Firmlink, bulk, ffi, firmlinks};
use crate::platform::TCC_PROBES;
use crate::platform::posix::{self, unlink};
use crate::{AtimeUpdates, MountPoint, Normalization, VolumeClass, VolumeInfo, WalkOptions};

/// The volume holding `path`. Free bytes are `f_bavail × f_bsize`, what an
/// unprivileged user can still write; used ones `(f_blocks − f_bfree) ×
/// f_bsize`, the same on APFS, which holds nothing back for root.
pub(in crate::platform) fn of(path: &Path) -> io::Result<VolumeInfo> {
    let c_path = posix::c_path(path)?;
    let fs = ffi::statfs(&c_path)?;
    let dev = bulk::dev(posix::lstat(&c_path)?.st_dev);
    let mut volume = describe(&fs, dev);
    volume.case_sensitive = posix::c_path(&volume.mount_point)
        .ok()
        .and_then(|c| ffi::pathconf(&c, libc::_PC_CASE_SENSITIVE))
        .map(|value| value != 0);
    Ok(volume)
}

/// The volume holding the file open on `fd`, read through it: `fstatfs`,
/// and `fpathconf` for its case sensitivity. What [`of`] reads of a path,
/// of the object the descriptor holds, whatever its path leads to now.
pub(in crate::platform) fn of_fd(fd: BorrowedFd<'_>) -> io::Result<VolumeInfo> {
    let fs = ffi::fstatfs(fd)?;
    let mut volume = describe(&fs, ffi::fsid_dev(&fs));
    volume.case_sensitive = ffi::fpathconf(fd, libc::_PC_CASE_SENSITIVE).map(|value| value != 0);
    Ok(volume)
}

/// The volume whose own device is `dev` in the kernel's record of its
/// mounts, as [`mount_info`] finds it first, never reading a path: `NotFound`
/// where the record has none.
pub(in crate::platform) fn mount_info_of_dev(dev: u64) -> io::Result<VolumeInfo> {
    ffi::mounted_volumes()?
        .iter()
        .find(|fs| ffi::fsid_dev(fs) == dev)
        .map(|fs| describe(fs, 0))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no mount of the device"))
}

/// The volume mounted at `path` from the kernel's record of its mounts,
/// without asking the volume anything, so its case sensitivity is left
/// unknown; a path that is not a mount point (a firmlink) is read with
/// `statfs`. The walk fills in the device.
pub(in crate::platform) fn mount_info(path: &Path, dev: u64) -> io::Result<VolumeInfo> {
    let mounted = ffi::mounted_volumes()?;
    let target = path.as_os_str().as_bytes();
    // By identity first: the walk may reach a mount point by another path
    // (a root holding `..`, or /System/Volumes/Data/Volumes/X for
    // /Volumes/X), and a statfs of it there could block on a dead server.
    let by_dev = mounted.iter().find(|fs| ffi::fsid_dev(fs) == dev);
    match by_dev.or_else(|| mounted.iter().find(|fs| c_chars(&fs.f_mntonname) == target)) {
        Some(fs) => Ok(describe(fs, 0)),
        None => of(path),
    }
}

/// The path the system gives now for the directory open on `fd`, with no
/// firmlink in it; past `MAXPATHLEN`, where `fcntl` gives none, by the
/// directory's id.
pub(in crate::platform) fn fd_path(fd: BorrowedFd<'_>) -> io::Result<PathBuf> {
    ffi::nofirmlink_path(fd)
        .or_else(|_| ffi::path_by_id(ffi::fstatfs(fd)?.f_fsid, unlink::fd_ident(fd)?.1))
        .map(|path| PathBuf::from(OsString::from_vec(path)))
}

/// The mount point nearest `dir` at it or under it in the kernel's record
/// of its mounts (`getfsstat(2)` with `MNT_NOWAIT`, as `getmntinfo(3)` reads
/// it), read now, without asking any volume. `dir` is absolute and resolved.
///
/// # Errors
///
/// When the record cannot be read, or holds no mount holding `dir`.
pub(in crate::platform) fn mount_point_under(dir: &Path) -> io::Result<Option<PathBuf>> {
    let points: Vec<PathBuf> = ffi::mounted_volumes()?
        .iter()
        .map(|fs| PathBuf::from(OsStr::from_bytes(&c_chars(&fs.f_mntonname))))
        .collect();
    nearest_under(firmlinks(), &points, dir)
}

/// The mount point of `points` nearest `dir` at it or under it, comparing
/// whole components. A directory of the Data volume has two paths, by the
/// firmlinks of `table` and under the volume's mount point, and a mount
/// point is recorded by the one it was mounted at (`/private/tmp/a/m`, or
/// `/System/Volumes/Data/private/tmp/a/m`): `dir` is compared in both.
fn nearest_under(
    table: &[Firmlink],
    points: &[PathBuf],
    dir: &Path,
) -> io::Result<Option<PathBuf>> {
    let mut spellings = vec![dir.to_owned()];
    if let Some((through, data)) = data_paths(table, dir) {
        spellings.extend(through);
        spellings.push(data);
    }
    if !points
        .iter()
        .any(|point| spellings.iter().any(|path| path.starts_with(point)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the mount table lists no mount holding the directory",
        ));
    }
    Ok(points
        .iter()
        .filter(|point| spellings.iter().any(|path| point.starts_with(path)))
        .min_by_key(|point| point.components().count())
        .cloned())
}

/// Every mount in the kernel's record of its mounts (`getfsstat(2)` with
/// `MNT_NOWAIT`), read now without asking any volume: its device, and where
/// it is mounted, below `dir` as [`spelled_below`] spells it.
pub(in crate::platform) fn mounts(dir: &Path) -> io::Result<Vec<MountPoint>> {
    let mounted = ffi::mounted_volumes()?;
    Ok(spelled_below(
        firmlinks(),
        mounted.iter().map(|fs| MountPoint {
            path: PathBuf::from(OsStr::from_bytes(&c_chars(&fs.f_mntonname))),
            dev: ffi::fsid_dev(fs),
        }),
        dir,
    ))
}

/// `mounts`, each one below `dir` by any of its paths and any of `dir`'s
/// (a directory of the Data volume has one through a firmlink of `table`
/// and one under the volume's mount point, [`data_paths`]) once for each
/// path it has there, spelled below `dir` as `dir` is; any other as it is.
/// A walk of `/` reaches a mount on the Data volume through the firmlink,
/// whatever path it was mounted at.
fn spelled_below(
    table: &[Firmlink],
    mounts: impl IntoIterator<Item = MountPoint>,
    dir: &Path,
) -> Vec<MountPoint> {
    let spellings = |path: &Path| {
        let mut all = vec![path.to_owned()];
        if let Some((through, data)) = data_paths(table, path) {
            all.extend(through);
            all.push(data);
        }
        all
    };
    let dirs = spellings(dir);
    let mut listed = Vec::new();
    for mount in mounts {
        let mut below: Vec<PathBuf> = spellings(&mount.path)
            .iter()
            .flat_map(|path| {
                dirs.iter().filter_map(move |at| {
                    path.strip_prefix(at)
                        .ok()
                        .filter(|rest| !rest.as_os_str().is_empty())
                        .map(|rest| dir.join(rest))
                })
            })
            .collect();
        below.sort();
        below.dedup();
        if below.is_empty() {
            listed.push(mount);
        } else {
            listed.extend(below.into_iter().map(|path| MountPoint {
                path,
                dev: mount.dev,
            }));
        }
    }
    listed
}

/// A volume record from its `statfs`, case sensitivity not read: an APFS
/// volume's space is its container's ([`container`]).
fn describe(fs: &libc::statfs, dev: u64) -> VolumeInfo {
    let block = u64::from(fs.f_bsize);
    let fs_type = String::from_utf8_lossy(&c_chars(&fs.f_fstypename)).to_lowercase();
    let mount_point = PathBuf::from(OsStr::from_bytes(&c_chars(&fs.f_mntonname)));
    let space = (fs_type == "apfs")
        .then(|| container(&c_chars(&fs.f_mntfromname)))
        .flatten();
    // An APFS volume's free blocks are its container's, less the blocks
    // only it uses (`df` shows those as its used): its container's used
    // bytes are its size less the free space it shares, where no blocks
    // are held back for root.
    let used_free = if fs_type == "apfs" {
        fs.f_bavail
    } else {
        fs.f_bfree
    };
    VolumeInfo {
        dev,
        mnt_id: dev,
        mount_point,
        class: class(&fs_type),
        read_only: fs.f_flags & flag(libc::MNT_RDONLY) != 0,
        case_sensitive: None,
        normalization: if fs_type == "apfs" || fs_type == "hfs" {
            Normalization::Insensitive
        } else {
            Normalization::None
        },
        options: options(fs.f_flags),
        atime_updates: Some(atime_updates(fs.f_flags)),
        fs_type,
        total_bytes: fs.f_blocks.saturating_mul(block),
        free_bytes: fs.f_bavail.saturating_mul(block),
        used_bytes: Some(fs.f_blocks.saturating_sub(used_free).saturating_mul(block)),
        space,
        reason: None,
        fsevents: None,
    }
}

/// The APFS container an APFS volume mounted from `from` (`f_mntfromname`)
/// is a volume of: the disk its device is a slice of, `disk3` for
/// `/dev/disk3s5` and for the System volume's snapshot `/dev/disk3s1s1`
/// (mounted as `name@/dev/disk3s1` too). The container's volumes report its
/// size and free space, each read at its own moment. `None` for a source
/// that names no slice of a disk.
fn container(from: &[u8]) -> Option<String> {
    let device = from.rsplit(|&b| b == b'@').next()?;
    let name = device.strip_prefix(b"/dev/")?.strip_prefix(b"disk")?;
    let digits = name.iter().take_while(|b| b.is_ascii_digit()).count();
    let rest = &name[digits..];
    let slice = rest.strip_prefix(b"s")?;
    if digits == 0 || !slice.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(format!("disk{}", String::from_utf8_lossy(&name[..digits])))
}

/// The platform matrix's class of a macOS filesystem type, as Linux's
/// table classes the types both systems mount: 9p and virtiofs (a virtual
/// machine's host folders) network, tmpfs memory. Xsan's `acfs`, storage
/// that other machines share, is network, as Linux classes cluster
/// filesystems (GPFS, Lustre, Ceph). `nullfs`, which shows another
/// directory at a second place, is local: Linux classes a bind mount by
/// the filesystem it shows, and a `nullfs` mount names none.
pub(super) fn class(fs_type: &str) -> VolumeClass {
    match fs_type {
        "devfs" => VolumeClass::Kernel,
        "autofs" | "nfs" | "smbfs" | "afpfs" | "webdav" | "ftp" | "cifs" | "9p" | "virtiofs"
        | "acfs" => VolumeClass::Network,
        t if t.starts_with("fuse") || t.starts_with("macfuse") || t.starts_with("osxfuse") => {
            VolumeClass::Network
        }
        "tmpfs" => VolumeClass::Memory,
        "msdos" | "exfat" | "hfs" | "ntfs" | "lifs" => VolumeClass::Foreign,
        "cd9660" | "udf" => VolumeClass::ReadOnlyImage,
        _ => VolumeClass::Local,
    }
}

/// `MNT_STRICTATIME` of `<sys/mount.h>`, which the `libc` crate does not
/// declare: every read updates the access time.
const MNT_STRICTATIME: u32 = 0x8000_0000;

/// How reads move the access times of a volume mounted with `flags`: never
/// on a read-only volume or under `MNT_NOATIME`, on every read under
/// `MNT_STRICTATIME`, and otherwise only on the first read after a change,
/// macOS's default (a read moves the access time only when it is earlier
/// than the modification time: equal times never move, and a later change
/// time does not count).
pub(super) fn atime_updates(flags: u32) -> AtimeUpdates {
    if flags & (flag(libc::MNT_RDONLY) | flag(libc::MNT_NOATIME)) != 0 {
        AtimeUpdates::Never
    } else if flags & MNT_STRICTATIME != 0 {
        AtimeUpdates::EveryRead
    } else {
        AtimeUpdates::FirstRead
    }
}

/// A `MNT_*` constant as `f_flags`' type.
fn flag(value: libc::c_int) -> u32 {
    value.cast_unsigned()
}

/// The mount options `f_flags` holds, in `mount(8)`'s words.
pub(super) fn options(flags: u32) -> Vec<String> {
    let mut options = vec![if flags & flag(libc::MNT_RDONLY) != 0 {
        "ro"
    } else {
        "rw"
    }];
    for (bit, name) in [
        (flag(libc::MNT_NOATIME), "noatime"),
        (MNT_STRICTATIME, "strictatime"),
        (flag(libc::MNT_NOSUID), "nosuid"),
        (flag(libc::MNT_NODEV), "nodev"),
        (flag(libc::MNT_NOEXEC), "noexec"),
        (flag(libc::MNT_LOCAL), "local"),
    ] {
        if flags & bit != 0 {
            options.push(name);
        }
    }
    options.into_iter().map(str::to_owned).collect()
}

/// The bytes of a NUL-terminated `char` array, without the NUL.
fn c_chars(chars: &[libc::c_char]) -> Vec<u8> {
    chars
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c.cast_unsigned())
        .collect()
}

/// Whether a walk of `root` under `opts` reaches `path`, both absolute and
/// resolved. A directory of the Data volume has two paths, one through a
/// firmlink (`/Users/a`) and one under the volume's mount point
/// (`/System/Volumes/Data/Users/a`), and resolving a path keeps the one it
/// was given. By the provider's rule for the Data volume (`skip`), a walk
/// reaches the directory from any root its firmlink path lies under, and
/// from a root its mount point path lies under when that root is on the
/// Data volume or the walk enters the mount point, which `-x` keeps out but
/// for a root that holds every firmlink (`/`).
pub(in crate::platform) fn reaches(root: &Path, path: &Path, opts: &WalkOptions) -> bool {
    reaches_by(firmlinks(), root, path, opts.one_file_system)
}

/// [`reaches`], by the firmlinks of `table`.
fn reaches_by(table: &[Firmlink], root: &Path, path: &Path, one_file_system: bool) -> bool {
    let Some((through, data)) = data_paths(table, path) else {
        return path.starts_with(root);
    };
    let enters_mount =
        !one_file_system || root.starts_with(DATA_MOUNT) || super::holds_every(table, root);
    through.is_some_and(|through| through.starts_with(root))
        || (enters_mount && data.starts_with(root))
}

/// The two paths of `path`, absolute and resolved, when it lies on the Data
/// volume by `table`: through the firmlink that leads to it (`None` where
/// none does) and under the volume's mount point. `None` for a path off the
/// Data volume, which has one path.
fn data_paths(table: &[Firmlink], path: &Path) -> Option<(Option<PathBuf>, PathBuf)> {
    if let Ok(rel) = path.strip_prefix(DATA_MOUNT) {
        let through = table
            .iter()
            .filter_map(|link| Some((link, rel.strip_prefix(&link.target).ok()?)))
            .max_by_key(|(link, _)| link.target.components().count())
            .map(|(link, rest)| link.source.join(rest).components().collect());
        return Some((through, path.to_owned()));
    }
    let (link, rest) = table
        .iter()
        .filter_map(|link| Some((link, path.strip_prefix(&link.source).ok()?)))
        .max_by_key(|(link, _)| link.source.components().count())?;
    let data = Path::new(DATA_MOUNT).join(&link.target).join(rest);
    Some((Some(path.to_owned()), data.components().collect()))
}

/// `path` relative to `root`, both absolute and resolved, by each of its
/// paths that lies at or below `root`: on the Data volume, through its
/// firmlink and under the volume's mount point ([`data_paths`]); elsewhere
/// its one path.
pub(in crate::platform) fn below(root: &Path, path: &Path) -> Vec<PathBuf> {
    below_by(firmlinks(), root, path)
}

/// [`below`], by the firmlinks of `table`.
fn below_by(table: &[Firmlink], root: &Path, path: &Path) -> Vec<PathBuf> {
    let paths = match data_paths(table, path) {
        Some((through, data)) => through.into_iter().chain([data]).collect(),
        None => vec![path.to_owned()],
    };
    paths
        .iter()
        .filter_map(|path| path.strip_prefix(root).ok())
        .map(Path::to_path_buf)
        .collect()
}

/// Whether this process lacks Full Disk Access: opening each of
/// [`TCC_PROBES`] under `home` failed with `EPERM`, the privacy protections'
/// refusal (a folder that is not there fails with `ENOENT`, one the mode
/// bits close with `EACCES`). Under `denied` (`DUSCOPE_TEST_TCC`) every
/// open is refused as TCC would refuse it, and nothing is opened.
pub(in crate::platform) fn full_disk_access_missing(home: &Path, denied: bool) -> bool {
    refused(TCC_PROBES.map(|rel| {
        if denied {
            Some(libc::EPERM)
        } else {
            fs::read_dir(home.join(rel))
                .err()
                .and_then(|e| e.raw_os_error())
        }
    }))
}

/// Whether the probe's opens, by their error numbers (`None` for one that
/// succeeded), were all refused by the privacy protections.
fn refused(errnos: [Option<i32>; 2]) -> bool {
    errnos.iter().all(|&errno| errno == Some(libc::EPERM))
}

/// How many ancestors [`host_app`] looks at before it gives up: a process
/// tree is never this deep, but a cycle of recycled ids must end.
const MAX_ANCESTORS: usize = 64;

/// The app a Full Disk Access grant for this process belongs to: the
/// outermost app bundle the nearest ancestor that runs from one runs from
/// (a helper inside `Visual Studio Code.app` names `Visual Studio Code`).
/// Parents are read with `PROC_PIDT_SHORTBSDINFO`, which answers for
/// another user's process too (`login`, between a terminal and its shell, is
/// root's), where `PROC_PIDTBSDINFO` refuses.
pub(in crate::platform) fn host_app() -> Option<String> {
    let mut pid = libc::pid_t::try_from(std::os::unix::process::parent_id()).ok()?;
    for _ in 0..MAX_ANCESTORS {
        if pid <= 1 {
            return None;
        }
        if let Some(app) = pid_path(pid).as_deref().and_then(app_name) {
            return Some(app);
        }
        pid = parent_of(pid)?;
    }
    None
}

/// The executable process `pid` runs (`proc_pidpath`).
fn pid_path(pid: libc::pid_t) -> Option<PathBuf> {
    let mut buf = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE.unsigned_abs() as usize];
    let len = u32::try_from(buf.len()).ok()?;
    // SAFETY: the buffer is writable for `len` bytes, which proc_pidpath
    // never writes past; it returns how many it wrote, or 0 or less.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), len) };
    let n = usize::try_from(n)
        .ok()
        .filter(|&n| n > 0 && n <= buf.len())?;
    buf.truncate(n);
    Some(PathBuf::from(OsStr::from_bytes(&buf)))
}

/// The parent of process `pid`.
fn parent_of(pid: libc::pid_t) -> Option<libc::pid_t> {
    // SAFETY: proc_bsdshortinfo is plain integers and bytes, for which all
    // zeroes is a valid value.
    let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdshortinfo>()).ok()?;
    // SAFETY: `info` is writable for `size` bytes, the size of the record
    // the flavor fills; proc_pidinfo returns how many bytes it wrote.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDT_SHORTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    (n == size)
        .then(|| libc::pid_t::try_from(info.pbsi_ppid).ok())
        .flatten()
}

/// The outermost app bundle in `path`, without its `.app`.
fn app_name(path: &Path) -> Option<String> {
    path.components().find_map(|c| match c {
        Component::Normal(name) => name
            .to_str()?
            .strip_suffix(".app")
            .filter(|app| !app.is_empty())
            .map(str::to_owned),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        app_name, container, describe, full_disk_access_missing, host_app, nearest_under,
        reaches_by, refused,
    };
    use crate::WalkOptions;

    #[test]
    fn p5_core_04_a_mount_point_is_found_under_a_folder_by_either_of_its_paths() {
        let table: Vec<super::Firmlink> = [b"/Users\tUsers".as_slice(), b"/private\tprivate"]
            .into_iter()
            .filter_map(super::Firmlink::parse)
            .collect();
        let points: Vec<PathBuf> = [
            "/",
            "/dev",
            "/System/Volumes/Data",
            "/System/Volumes/VM",
            // Mounted at the firmlink's path, and at the Data volume's.
            "/private/tmp/a/m",
            "/System/Volumes/Data/Users/u/b/deep/m",
            "/Volumes/USB",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        let under = |dir: &str| {
            nearest_under(&table, &points, Path::new(dir))
                .unwrap()
                .map(|p| p.to_string_lossy().into_owned())
        };
        // A folder by either path finds the mount recorded by the other.
        for dir in ["/private/tmp/a", "/System/Volumes/Data/private/tmp/a"] {
            assert_eq!(under(dir).as_deref(), Some("/private/tmp/a/m"), "{dir}");
        }
        for dir in ["/Users/u/b", "/System/Volumes/Data/Users/u/b", "/Users/u"] {
            assert_eq!(
                under(dir).as_deref(),
                Some("/System/Volumes/Data/Users/u/b/deep/m"),
                "{dir}"
            );
        }
        // The mount point itself, and the nearest of several under a folder.
        assert_eq!(
            under("/private/tmp/a/m").as_deref(),
            Some("/private/tmp/a/m")
        );
        assert_eq!(
            under("/System/Volumes").as_deref(),
            Some("/System/Volumes/Data")
        );
        // Whole components, and folders that hold none.
        for dir in ["/private/tmp/ab", "/private/tmp/a/n", "/Users/v", "/opt/x"] {
            assert_eq!(under(dir), None, "{dir}");
        }
        // A table with no mount holding the folder is not trusted.
        assert!(nearest_under(&table, &points[4..], Path::new("/opt/x")).is_err());
        // The kernel's own record holds / and what is mounted under
        // /System/Volumes, and nothing under a fresh folder.
        let env = duscope_testkit::TestEnv::new();
        let fresh = std::fs::canonicalize(env.tmp_dir()).unwrap();
        assert_eq!(super::mount_point_under(&fresh).unwrap(), None);
        assert!(
            super::mount_point_under(Path::new("/System/Volumes"))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn p5_core_20_macos_a_mount_below_a_folder_is_listed_by_each_of_its_paths_there() {
        use crate::MountPoint;
        let table: Vec<super::Firmlink> = [b"/Users\tUsers".as_slice(), b"/private\tprivate"]
            .into_iter()
            .filter_map(super::Firmlink::parse)
            .collect();
        let mounts = [
            ("/", 1),
            ("/System/Volumes/Data", 2),
            // Mounted at the firmlink's path, and at the Data volume's.
            ("/private/tmp/a/m", 3),
            ("/System/Volumes/Data/Users/u/b/m", 4),
            // Two stacked on one point.
            ("/private/tmp/a/s", 5),
            ("/private/tmp/a/s", 6),
            ("/Volumes/USB", 7),
        ]
        .map(|(path, dev)| MountPoint {
            path: PathBuf::from(path),
            dev,
        });
        let listed = |dir: &str| -> Vec<(String, u64)> {
            super::spelled_below(&table, mounts.clone(), Path::new(dir))
                .into_iter()
                .map(|m| (m.path.to_string_lossy().into_owned(), m.dev))
                .collect()
        };
        let pair = |path: &str, dev| (path.to_owned(), dev);
        // Below the folder, by either of its paths, as the folder is spelled.
        for dir in ["/private/tmp/a", "/System/Volumes/Data/private/tmp/a"] {
            let all = listed(dir);
            for (rest, dev) in [("m", 3), ("s", 5), ("s", 6)] {
                let below = pair(&format!("{dir}/{rest}"), dev);
                assert_eq!(all.iter().filter(|m| **m == below).count(), 1, "{dir}");
            }
            // The others as the table spells them.
            assert!(all.contains(&pair("/Volumes/USB", 7)), "{dir}");
            assert!(all.contains(&pair("/", 1)), "{dir}");
            assert_eq!(all.len(), mounts.len(), "{dir}: {all:?}");
        }
        for dir in ["/Users/u", "/System/Volumes/Data/Users/u"] {
            assert!(
                listed(dir).contains(&pair(&format!("{dir}/b/m"), 4)),
                "{dir}"
            );
        }
        // Below /, a mount on the Data volume once by each path it has there.
        let root = listed("/");
        for path in ["/private/tmp/a/m", "/System/Volumes/Data/private/tmp/a/m"] {
            assert!(root.contains(&pair(path, 3)), "{path}");
        }
        for path in ["/Users/u/b/m", "/System/Volumes/Data/Users/u/b/m"] {
            assert!(root.contains(&pair(path, 4)), "{path}");
        }
        // Whole components: nothing is below a folder whose name it extends,
        // and the folder itself is not below it.
        assert!(
            !listed("/private/tmp/ab")
                .iter()
                .any(|m| m.0.contains("/ab/"))
        );
        assert!(listed("/private/tmp/a/m").contains(&pair("/private/tmp/a/m", 3)));
        // The kernel's own record: / on the device the walk reports for it
        // (its own volume's, which `stat` does not give: it reports the
        // volume group's), and nothing below a fresh folder.
        let env = duscope_testkit::TestEnv::new();
        let fresh = std::fs::canonicalize(env.tmp_dir()).unwrap();
        let real = super::mounts(&fresh).unwrap();
        assert!(!real.iter().any(|m| m.path.starts_with(&fresh)), "{real:?}");
        let opts = WalkOptions::default();
        let walked =
            crate::Provider::root(&*crate::provider(&opts).unwrap(), Path::new("/"), &opts)
                .unwrap()
                .dev;
        assert!(
            real.iter()
                .any(|m| m.path == Path::new("/") && m.dev == walked),
            "{walked}: {real:?}"
        );
    }

    #[test]
    fn p5_walk_14_macos_an_apfs_volume_names_its_container() {
        let named = |from: &[u8]| container(from);
        for from in [
            b"/dev/disk3s5".as_slice(),
            b"/dev/disk3s1s1",
            b"com.apple.os.update-0123ABCD@/dev/disk3s1",
        ] {
            assert_eq!(named(from).as_deref(), Some("disk3"), "{from:?}");
        }
        assert_eq!(named(b"/dev/disk12s2").as_deref(), Some("disk12"));
        // Not a slice of a disk: a whole disk, a network share, devfs.
        for from in [
            b"/dev/disk3".as_slice(),
            b"/dev/disks3",
            b"/dev/disk3sx",
            b"//user@server/share",
            b"devfs",
            b"map auto_home",
            b"",
        ] {
            assert_eq!(named(from), None, "{from:?}");
        }
        // A statfs record of 1,000 blocks, 350 free to a user and `bfree`
        // free: a volume's used bytes count every block not free, its free
        // ones what a user can write; an APFS volume names its container,
        // a volume of another type none.
        let record = |fs_type: &[u8], from: &[u8], bfree: u64| {
            // SAFETY: statfs is plain integers and byte arrays, for which
            // all zeroes is a valid value.
            let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
            fs.f_bsize = 4096;
            fs.f_blocks = 1_000;
            fs.f_bfree = bfree;
            fs.f_bavail = 350;
            for (to, from) in [
                (&mut fs.f_fstypename[..], fs_type),
                (&mut fs.f_mntfromname[..], from),
            ] {
                for (c, &b) in to.iter_mut().zip(from) {
                    *c = b.cast_signed();
                }
            }
            fs
        };
        let hfs = describe(&record(b"hfs", b"/dev/disk4s2", 400), 7);
        assert_eq!(
            (hfs.total_bytes, hfs.free_bytes, hfs.used_bytes),
            (1_000 * 4096, 350 * 4096, Some(600 * 4096))
        );
        assert_eq!(hfs.space, None);
        // An APFS volume counts free its container's free blocks and those
        // its other volumes use (`df` shows 20 used here): its used bytes
        // are the container's, all but the 350 free blocks.
        let apfs = describe(&record(b"apfs", b"/dev/disk3s5", 980), 7);
        assert_eq!(
            (apfs.total_bytes, apfs.free_bytes, apfs.used_bytes),
            (1_000 * 4096, 350 * 4096, Some(650 * 4096))
        );
        assert_eq!(apfs.space.as_deref(), Some("disk3"));
        // The system's own: / and its Data volume are one container's.
        let data = Path::new(super::DATA_MOUNT);
        if !data.is_dir() || super::firmlinks().is_empty() {
            duscope_testkit::skip("this system has no Data volume");
            return;
        }
        let (root, data) = (super::of(Path::new("/")).unwrap(), super::of(data).unwrap());
        assert!(root.space.is_some(), "{root:?}");
        assert_eq!(root.space, data.space);
        assert_eq!(root.total_bytes, data.total_bytes);
        for v in [&root, &data] {
            assert!(v.used_bytes.is_some_and(|u| u <= v.total_bytes), "{v:?}");
        }
    }

    #[test]
    fn p5_walk_03_the_probe_needs_both_folders_refused() {
        let (eperm, eacces, enoent) = (Some(libc::EPERM), Some(libc::EACCES), Some(libc::ENOENT));
        assert!(refused([eperm, eperm]));
        // One refused, the other missing (a home that never ran Mail),
        // unreadable by its mode, or opened: no conclusion.
        assert!(!refused([eperm, enoent]));
        assert!(!refused([eacces, eperm]));
        assert!(!refused([None, eperm]));
        assert!(!refused([enoent, enoent]));
    }

    #[test]
    fn p5_walk_03_a_home_without_the_folders_is_not_refused() {
        // A temporary home (never the real one): both folders are missing.
        let env = duscope_testkit::TestEnv::new();
        assert!(!full_disk_access_missing(&env.home(), false));
        assert!(full_disk_access_missing(&env.home(), true));
    }

    #[test]
    fn p5_walk_03_the_host_app_is_the_outermost_bundle() {
        let name = |p: &str| app_name(Path::new(p));
        assert_eq!(
            name("/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal").as_deref(),
            Some("Terminal")
        );
        assert_eq!(
            name(
                "/Applications/Visual Studio Code.app/Contents/Frameworks/\
                 Code Helper (Plugin).app/Contents/MacOS/Code Helper (Plugin)"
            )
            .as_deref(),
            Some("Visual Studio Code")
        );
        assert_eq!(name("/opt/homebrew/bin/claude"), None);
        assert_eq!(name("/Applications/.app/x"), None);
        // Whatever runs the tests, the lookup ends, and names a bundle when
        // it names anything.
        if let Some(app) = host_app() {
            assert!(!app.is_empty() && !app.contains('/'), "{app}");
        }
    }

    #[test]
    fn p5_walk_03_the_data_volume_path_reaches_the_home_library() {
        let table: Vec<super::Firmlink> = [
            b"/Users\tUsers".as_slice(),
            b"/private\tprivate",
            b"/System/Library/Caches\tSystem/Library/Caches",
        ]
        .into_iter()
        .filter_map(super::Firmlink::parse)
        .collect();
        let reaches = |root: &str, path: &str, one_file_system: bool| {
            reaches_by(&table, Path::new(root), Path::new(path), one_file_system)
        };
        let library = "/Users/a/Library";
        let data_library = "/System/Volumes/Data/Users/a/Library";
        // The Library, the home or a root above them, by either path: the
        // walk reaches the Library through the firmlink or on the Data
        // volume, under -x too. A home given by its Data volume path is the
        // same directory.
        for root in [
            "/",
            "/Users",
            "/Users/a",
            "/Users/a/Library",
            "/System/Volumes/Data",
            "/System/Volumes/Data/Users",
            "/System/Volumes/Data/Users/a",
            "/System/Volumes/Data/Users/a/Library",
        ] {
            for one_file_system in [false, true] {
                for path in [library, data_library] {
                    assert!(
                        reaches(root, path, one_file_system),
                        "{root} -x {one_file_system} {path}"
                    );
                }
            }
        }
        // Above the mount point and below /: the walk meets the Library
        // through the mount point, which -x keeps out.
        for root in ["/System", "/System/Volumes"] {
            for path in [library, data_library] {
                assert!(reaches(root, path, false), "{root} {path}");
                assert!(!reaches(root, path, true), "{root} -x {path}");
            }
        }
        // Roots that hold neither path.
        for root in [
            "/Users/b",
            "/Users/a/Documents",
            "/Users/a/Library/Caches",
            "/System/Volumes/Data/Users/b",
            "/System/Volumes/Data/Users/a/Documents",
            "/System/Volumes/Data/Users/a/Library/Caches",
            "/System/Volumes/Data/private",
            "/System/Library",
            "/private/tmp",
        ] {
            for one_file_system in [false, true] {
                for path in [library, data_library] {
                    assert!(
                        !reaches(root, path, one_file_system),
                        "{root} -x {one_file_system} {path}"
                    );
                }
            }
        }
        // A path no firmlink leads to has its one path.
        assert!(reaches("/opt", "/opt/a", false));
        assert!(!reaches("/System/Volumes/Data/opt", "/opt/a", false));
        // A line without its place on the Data volume names the same path.
        assert_eq!(
            super::Firmlink::parse(b"/Users"),
            super::Firmlink::parse(b"/Users\tUsers")
        );
        assert_eq!(super::Firmlink::parse(b""), None);
        assert_eq!(super::Firmlink::parse(b"/"), None);
        // The system's own table leads /Users onto the Data volume.
        if super::firmlinks().is_empty() {
            duscope_testkit::skip("this system has no firmlinks");
            return;
        }
        assert!(super::reaches(
            Path::new(super::DATA_MOUNT),
            Path::new(library),
            &WalkOptions::default()
        ));
    }

    /// A Data volume path no firmlink leads to is reached from / under -x
    /// too: a walk of /, which holds every firmlink, enters the volume's
    /// mount point whatever -x says, for what lies outside them. From
    /// /System or /System/Volumes, which hold the mount point and not every
    /// firmlink, -x keeps it out.
    #[test]
    fn p5_test_08a_slash_reaches_a_data_volume_path_outside_every_firmlink_under_x() {
        let table: Vec<super::Firmlink> = [
            b"/Users\tUsers".as_slice(),
            b"/private\tprivate",
            b"/System/Library/Caches\tSystem/Library/Caches",
        ]
        .into_iter()
        .filter_map(super::Firmlink::parse)
        .collect();
        let reaches = |root: &str, one_file_system: bool| {
            let path = Path::new("/System/Volumes/Data/sw/x");
            reaches_by(&table, Path::new(root), path, one_file_system)
        };
        for one_file_system in [false, true] {
            assert!(reaches("/", one_file_system), "-x {one_file_system}");
            assert!(
                reaches("/System/Volumes/Data", one_file_system),
                "-x {one_file_system}"
            );
            assert!(!reaches("/Users", one_file_system), "-x {one_file_system}");
        }
        for root in ["/System", "/System/Volumes"] {
            assert!(reaches(root, false), "{root}");
            assert!(!reaches(root, true), "{root} -x");
        }
    }

    #[test]
    fn p5_core_34_a_protected_folder_is_found_below_a_root_by_either_path() {
        let table: Vec<super::Firmlink> = [b"/Users\tUsers".as_slice(), b"/private\tprivate"]
            .into_iter()
            .filter_map(super::Firmlink::parse)
            .collect();
        let below = |root: &str, path: &str| -> Vec<PathBuf> {
            super::below_by(&table, Path::new(root), Path::new(path))
        };
        let mail = "/Users/a/Library/Mail";
        let data_mail = "/System/Volumes/Data/Users/a/Library/Mail";
        // The home by either path holds the folder by either path, at the
        // same place below it.
        for root in ["/Users/a", "/System/Volumes/Data/Users/a"] {
            for path in [mail, data_mail] {
                assert_eq!(
                    below(root, path),
                    [PathBuf::from("Library/Mail")],
                    "{root} {path}"
                );
            }
        }
        // A root above both paths holds it at each.
        assert_eq!(
            below("/", mail),
            [
                PathBuf::from("Users/a/Library/Mail"),
                PathBuf::from("System/Volumes/Data/Users/a/Library/Mail")
            ]
        );
        assert_eq!(
            below("/System/Volumes", data_mail),
            [PathBuf::from("Data/Users/a/Library/Mail")]
        );
        // The folder itself is its own root.
        assert_eq!(below(data_mail, mail), [PathBuf::new()]);
        // Roots that hold neither path, and a path no firmlink leads to.
        for root in ["/Users/b", "/System/Volumes/Data/Users/a/Documents", "/opt"] {
            for path in [mail, data_mail] {
                assert!(below(root, path).is_empty(), "{root} {path}");
            }
        }
        assert_eq!(below("/opt", "/opt/a"), [PathBuf::from("a")]);
        assert!(below("/System/Volumes/Data/opt", "/opt/a").is_empty());
        // By the system's own table: the home given by its Data volume path
        // holds both folders of the home given through the firmlink. Paths
        // alone: nothing is read but the table.
        if super::firmlinks().is_empty() {
            duscope_testkit::skip("this system has no firmlinks");
            return;
        }
        assert_eq!(
            crate::privacy_protected_below(
                Path::new("/System/Volumes/Data/Users/a"),
                Path::new("/Users/a")
            ),
            [
                PathBuf::from("Library/Mail"),
                PathBuf::from("Library/Safari")
            ]
        );
    }
}
