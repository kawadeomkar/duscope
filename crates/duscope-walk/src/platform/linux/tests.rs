//! P1-WALK-02: the Linux provider against `lstat`, its `statx` count, and
//! a wide directory spread over every worker; P5-WALK-04: listing timed
//! apart from `statx`; P5-WALK-13 (`mid_walk`): a mount made during the
//! walk; `one_table`: how often a checked walk reads the mount table.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::thread::{self, ThreadId};
use std::time::Duration;

use duscope_testkit::TestEnv;

use super::mounts::{Mount, parse_mountinfo};
use super::{LinuxProvider, dents};
use crate::tests::Gate;
use crate::{
    Counters, DirHandle, DirId, Entry, Kind, NameRef, Provider, STAT_BATCH, ScanError, ScanEvent,
    VolumeInfo, WalkOptions, walk_with,
};

mod mid_walk;
mod one_table;

/// Every entry of a walk by its path.
fn walk_paths(
    provider: &impl Provider,
    root: &Path,
    opts: &WalkOptions,
) -> BTreeMap<PathBuf, Entry> {
    let mut dirs: BTreeMap<DirId, PathBuf> = BTreeMap::new();
    let mut entries = BTreeMap::new();
    walk_with(provider, root, opts, |event| {
        if let ScanEvent::Entry(entry) = event {
            let path = if entry.dir == Some(DirId::ROOT) {
                root.to_owned()
            } else {
                dirs[&entry.parent].join(entry.name.as_os_str())
            };
            if let Some(id) = entry.dir {
                dirs.insert(id, path.clone());
            }
            entries.insert(path, entry);
        }
    })
    .unwrap();
    entries
}

#[test]
fn p1_walk_02_every_entry_matches_lstat() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let entries = walk_paths(&LinuxProvider::new(), &root, &WalkOptions::default());
    assert!(
        entries.len() > 100_000,
        "the fixture tree was walked: {}",
        entries.len()
    );
    for (path, entry) in &entries {
        let meta = fs::symlink_metadata(path).unwrap();
        let file_type = meta.file_type();
        let kind = if file_type.is_dir() {
            Kind::Dir
        } else if file_type.is_file() {
            Kind::File
        } else if file_type.is_symlink() {
            Kind::Symlink
        } else if file_type.is_socket() {
            Kind::Socket
        } else if file_type.is_fifo() {
            Kind::Fifo
        } else if file_type.is_char_device() {
            Kind::Char
        } else {
            Kind::Block
        };
        assert_eq!(entry.kind, kind, "{path:?}");
        let allocated = match kind {
            Kind::Socket | Kind::Fifo | Kind::Char | Kind::Block => 0,
            _ => meta.blocks() * 512,
        };
        assert_eq!(entry.allocated, allocated, "allocated {path:?}");
        assert_eq!(entry.apparent, meta.size(), "apparent {path:?}");
        let ns = |s: i64, n: i64| s * 1_000_000_000 + n;
        assert_eq!(
            entry.mtime_ns,
            ns(meta.mtime(), meta.mtime_nsec()),
            "mtime {path:?}"
        );
        assert_eq!(
            entry.ctime_ns,
            ns(meta.ctime(), meta.ctime_nsec()),
            "ctime {path:?}"
        );
        assert_eq!(entry.dev, meta.dev(), "dev {path:?}");
        assert_eq!(entry.ino, meta.ino(), "ino {path:?}");
        assert_eq!(u64::from(entry.nlink), meta.nlink(), "nlink {path:?}");
        assert_ne!(
            entry.mnt_id, 0,
            "the kernel reports mount ids (5.8): {path:?}"
        );
    }
}

#[test]
fn p1_walk_02_one_statx_per_entry() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let provider = LinuxProvider::new();
    let mut summary = None;
    let opts = WalkOptions {
        threads: 4,
        ..WalkOptions::default()
    };
    summary.replace(walk_with(&provider, &root, &opts, |_| {}).unwrap());
    let summary = summary.unwrap();
    // Every listed name is read once, the root included; nothing else is
    // stat'ed, by statx or otherwise (the provider makes no lstat call),
    // except a directory's own subvolume where a child reports one (btrfs
    // and bcachefs on 6.10 and later; never on the CI runners' ext4).
    let calls = provider.statx_calls.load(Ordering::Relaxed) as u64;
    let subvol = provider.subvol_reads.load(Ordering::Relaxed) as u64;
    assert_eq!(calls, summary.entries + summary.entry_errors + subvol);
}

/// Records which threads read the stat batches of the wrapped provider.
struct Threads<'a> {
    inner: &'a LinuxProvider,
    batches: Mutex<Vec<(usize, ThreadId)>>,
    /// Each worker's first batch waits here until every worker has one.
    gate: Gate,
}

impl Provider for Threads<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn read_dir_split(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
    ) -> io::Result<()> {
        self.inner.read_dir_split(dir, opts, out, errs, later)
    }

    fn stat_names(
        &self,
        dir: &DirHandle,
        names: &[NameRef],
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.batches
            .lock()
            .unwrap()
            .push((names.len(), thread::current().id()));
        self.gate.pass();
        self.inner.stat_names(dir, names, opts, out, errs)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

#[test]
fn p1_walk_02_a_wide_directory_is_read_by_every_worker() {
    let env = TestEnv::new();
    let root = env.fixtures().case_root("wide-directory");
    let inner = LinuxProvider::new();
    let workers = 4;
    let provider = Threads {
        inner: &inner,
        batches: Mutex::new(Vec::new()),
        gate: Gate::new(workers),
    };
    let opts = WalkOptions {
        threads: workers,
        ..WalkOptions::default()
    };
    let summary = walk_with(&provider, &root, &opts, |_| {}).unwrap();
    let batches = provider.batches.lock().unwrap();
    let names: usize = batches.iter().map(|&(len, _)| len).sum();
    // The directory's first 1,024 names are read with its listing; the
    // other 98,976 go out in 97 batches.
    assert_eq!(summary.entries, 100_001, "the directory and its files");
    assert_eq!(names, 100_000 - STAT_BATCH);
    assert_eq!(batches.len(), (100_000 - STAT_BATCH).div_ceil(STAT_BATCH));
    let threads: HashSet<ThreadId> = batches.iter().map(|&(_, thread)| thread).collect();
    assert_eq!(
        threads.len(),
        workers,
        "every worker read some of the batches"
    );
}

#[test]
fn p1_walk_02_listings_parse_dirent_records() {
    // d_ino, d_off, d_reclen, d_type, name, NUL, padding to 8 bytes.
    let record = |name: &[u8]| {
        let reclen = (19 + name.len() + 1).div_ceil(8) * 8;
        let mut r = vec![0u8; reclen];
        r[16..18].copy_from_slice(&u16::try_from(reclen).unwrap().to_ne_bytes());
        r[18] = 8;
        r[19..19 + name.len()].copy_from_slice(name);
        r
    };
    let mut buf = Vec::new();
    for name in [
        &b"."[..],
        b"..",
        b"a",
        b"\xff\xfe-not-utf8",
        b"long-name-of-twenty",
    ] {
        buf.extend(record(name));
    }
    let mut names = Vec::new();
    dents::parse(&buf, &mut names).unwrap();
    let names: Vec<&[u8]> = names.iter().map(NameRef::as_bytes).collect();
    assert_eq!(
        names,
        [&b"a"[..], b"\xff\xfe-not-utf8", b"long-name-of-twenty"]
    );

    let mut short = record(b"cut");
    short.truncate(20);
    assert!(dents::parse(&short, &mut Vec::new()).is_err());
}

#[test]
fn p5_sec_12_a_dirent_whose_name_is_not_one_component_is_never_an_entry() {
    // Hand-packed `linux_dirent64` records, as a filesystem's driver could
    // give them past a kernel's own check (Linux 5.4 and later refuse a
    // name holding `/`): `.` and `..` are dropped, as every listing gives
    // them; a name that is not one path component is refused, and the walk
    // warns of it and counts it as an entry that could not be read, with
    // no name (it ends at its first NUL, so `a\0b` is `a`).
    let record = |name: &[u8]| {
        let reclen = (19 + name.len() + 1).div_ceil(8) * 8;
        let mut r = vec![0u8; reclen];
        r[16..18].copy_from_slice(&u16::try_from(reclen).unwrap().to_ne_bytes());
        r[18] = 4;
        r[19..19 + name.len()].copy_from_slice(name);
        r
    };
    let mut buf = Vec::new();
    for name in [&b"."[..], b"..", b"a/b", b"/etc", b"", b"ok"] {
        buf.extend(record(name));
    }
    let (mut names, mut refused) = (Vec::new(), Vec::new());
    dents::parse_into(&buf, &mut names, &mut refused).unwrap();
    let names: Vec<&[u8]> = names.iter().map(NameRef::as_bytes).collect();
    assert_eq!(names, [&b"ok"[..]]);
    let refused: Vec<&[u8]> = refused.iter().map(NameRef::as_bytes).collect();
    assert_eq!(refused, [&b"a/b"[..], b"/etc", b""]);
}

#[test]
fn p1_walk_02_mountinfo_lines_parse() {
    let text = b"22 1 0:21 / /proc rw,nosuid shared:12 - proc proc rw\n\
        36 35 98:0 /mnt1 /mnt/with\\040space rw,noatime master:1 - ext4 /dev/root rw\n\
        garbage\n";
    assert_eq!(
        parse_mountinfo(text),
        [
            Mount {
                id: 22,
                fs_dev: libc::makedev(0, 21),
                path: PathBuf::from("/proc"),
                fs_type: "proc".to_owned(),
                source: "proc".to_owned(),
                options: vec!["rw".to_owned(), "nosuid".to_owned(), "rw".to_owned()],
            },
            Mount {
                id: 36,
                fs_dev: libc::makedev(98, 0),
                path: PathBuf::from("/mnt/with space"),
                fs_type: "ext4".to_owned(),
                source: "/dev/root".to_owned(),
                options: vec!["rw".to_owned(), "noatime".to_owned(), "rw".to_owned()],
            },
        ]
    );
}

#[test]
fn p1_walk_02_the_volume_comes_from_mountinfo_and_statvfs() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let volume = LinuxProvider::new().volume(&root).unwrap();
    let meta = fs::symlink_metadata(&root).unwrap();
    assert_eq!(volume.dev, meta.dev());
    assert!(
        fs::canonicalize(&root)
            .unwrap()
            .starts_with(&volume.mount_point)
    );
    assert!(volume.total_bytes >= volume.free_bytes && volume.total_bytes > 0);
    assert!(!volume.fs_type.is_empty());
}

#[test]
fn p1_walk_05_full_attrs_match_lstat() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let opts = WalkOptions {
        attrs: crate::Attrs::Full,
        ..WalkOptions::default()
    };
    let entries = walk_paths(&LinuxProvider::new(), &root, &opts);
    let ns = |s: i64, n: i64| s * 1_000_000_000 + n;
    for (path, entry) in &entries {
        let meta = fs::symlink_metadata(path).unwrap();
        let full = entry
            .full
            .unwrap_or_else(|| panic!("no full attributes: {path:?}"));
        assert_eq!(full.mode, meta.mode(), "mode {path:?}");
        assert_eq!(
            (full.uid, full.gid),
            (meta.uid(), meta.gid()),
            "owner {path:?}"
        );
        assert_eq!(
            full.atime_ns,
            ns(meta.atime(), meta.atime_nsec()),
            "atime {path:?}"
        );
        // The creation time as std reads it, with its own `statx`, in a
        // glibc build; where std reads none (a musl build's std does not
        // call `statx`), as a `statx` of the path reads it. None where the
        // filesystem keeps none.
        let created = meta
            .created()
            .ok()
            .map(|time| {
                let since = time.duration_since(std::time::UNIX_EPOCH).unwrap();
                i64::try_from(since.as_nanos()).unwrap()
            })
            .or_else(|| {
                let c_path = crate::platform::posix::c_path(path).unwrap();
                let stx = super::statx::statx(None, &c_path, libc::STATX_BTIME).unwrap();
                (stx.stx_mask & libc::STATX_BTIME != 0)
                    .then(|| ns(stx.stx_btime.tv_sec, i64::from(stx.stx_btime.tv_nsec)))
            });
        assert_eq!(full.btime_ns, created, "btime {path:?}");
    }
    let basic = walk_paths(&LinuxProvider::new(), &root, &WalkOptions::default());
    assert!(basic.values().all(|entry| entry.full.is_none()));
}

#[test]
fn p1_walk_05_full_attrs_add_no_calls() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let count = |attrs| {
        let provider = LinuxProvider::new();
        let opts = WalkOptions {
            attrs,
            ..WalkOptions::default()
        };
        walk_with(&provider, &root, &opts, |_| {}).unwrap();
        provider.statx_calls.load(Ordering::Relaxed)
    };
    // The five attributes are mask bits of the same statx.
    assert_eq!(count(crate::Attrs::Full), count(crate::Attrs::Basic));
}

#[test]
fn p1_walk_06_mount_classes() {
    use super::mounts::{case_sensitive, class};
    use crate::VolumeClass;
    assert_eq!(class("ext4"), VolumeClass::Local);
    assert_eq!(class("proc"), VolumeClass::Kernel);
    assert_eq!(class("nfs4"), VolumeClass::Network);
    assert_eq!(class("fuse.sshfs"), VolumeClass::Network);
    assert_eq!(class("ceph"), VolumeClass::Network);
    assert_eq!(class("autofs"), VolumeClass::Network);
    assert_eq!(
        class("fuseblk"),
        VolumeClass::Foreign,
        "ntfs-3g on a local disk"
    );
    assert_eq!(class("tmpfs"), VolumeClass::Memory);
    assert_eq!(class("overlay"), VolumeClass::Overlay);
    assert_eq!(class("squashfs"), VolumeClass::ReadOnlyImage);
    assert_eq!(case_sensitive("exfat", &[]), Some(false));
    assert_eq!(case_sensitive("ntfs3", &["nocase".to_owned()]), Some(false));
    assert_eq!(case_sensitive("hfsplus", &[]), None);
    assert_eq!(case_sensitive("ext4", &[]), Some(true));
}

#[test]
fn p1_walk_06_the_fallback_root_has_a_mount_id() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let entry = crate::platform::fallback::FallbackProvider::default()
        .root(&root, &WalkOptions::default())
        .unwrap();
    assert_ne!(entry.mnt_id, 0);
}

#[test]
fn p1_walk_06_mount_info_reads_the_mount_table() {
    let info = super::mounts::Mounts::default()
        .mount_info(Path::new("/proc"))
        .unwrap();
    assert_eq!(info.class, crate::VolumeClass::Kernel);
    assert_eq!((info.total_bytes, info.free_bytes), (0, 0));
    // A local mount's sizes are read, as macOS's mount table gives them.
    let root = super::mounts::Mounts::default()
        .mount_info(Path::new("/"))
        .unwrap();
    if !matches!(
        root.class,
        crate::VolumeClass::Network | crate::VolumeClass::Kernel
    ) {
        assert!(root.total_bytes > 0, "{root:?}");
    }
}

#[test]
fn p1_walk_02_statx_attributes_become_flags_and_boundaries() {
    // SAFETY: statx is plain data; all zeros is a valid value.
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    stx.stx_mode = u16::try_from(libc::S_IFDIR).unwrap();
    let with = |stx: &libc::statx, bit: libc::c_int| {
        let mut stx = *stx;
        let bit = u64::from(bit.cast_unsigned());
        stx.stx_attributes_mask |= bit;
        stx.stx_attributes |= bit;
        super::statx::entry(NameRef::from("d"), &stx, crate::Attrs::Basic)
    };
    let plain = super::statx::entry(NameRef::from("d"), &stx, crate::Attrs::Basic);
    assert_eq!(plain.boundary, crate::Boundary::None);
    assert!(plain.flags.is_empty());
    let root = with(&stx, libc::STATX_ATTR_MOUNT_ROOT);
    assert_eq!(root.boundary, crate::Boundary::Mount);
    assert!(root.flags.contains(crate::Flags::MOUNT_ROOT));
    // An automount point not yet triggered is a boundary, not a mount root.
    let auto = with(&stx, libc::STATX_ATTR_AUTOMOUNT);
    assert_eq!(auto.boundary, crate::Boundary::Mount);
    assert!(!auto.flags.contains(crate::Flags::MOUNT_ROOT));
    let packed = with(&stx, libc::STATX_ATTR_COMPRESSED);
    assert!(packed.flags.contains(crate::Flags::COMPRESSED));
    // An attribute the kernel does not vouch for in the mask is not read,
    // the automount bit aside (P5-WALK-06).
    let mut unvouched = stx;
    unvouched.stx_attributes |=
        u64::from((libc::STATX_ATTR_MOUNT_ROOT | libc::STATX_ATTR_COMPRESSED).cast_unsigned());
    let read = super::statx::entry(NameRef::from("d"), &unvouched, crate::Attrs::Basic);
    assert_eq!(read.boundary, crate::Boundary::None);
    assert!(read.flags.is_empty());
}

#[test]
fn p5_walk_06_linux_an_automount_attribute_off_a_mount_root_is_untriggered() {
    // SAFETY: statx is plain data; all zeros is a valid value.
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    stx.stx_mode = u16::try_from(libc::S_IFDIR).unwrap();
    let bit = |b: libc::c_int| u64::from(b.cast_unsigned());
    let untriggered = |vouched: &[libc::c_int], set: &[libc::c_int]| {
        let mut stx = stx;
        for &b in vouched {
            stx.stx_attributes_mask |= bit(b);
        }
        for &b in set {
            stx.stx_attributes |= bit(b);
        }
        let entry = super::statx::entry(NameRef::from("d"), &stx, crate::Attrs::Basic);
        LinuxProvider::default().untriggered_automount(&entry)
    };
    let (root, auto) = (libc::STATX_ATTR_MOUNT_ROOT, libc::STATX_ATTR_AUTOMOUNT);
    // The trigger itself, read without triggering it, in the mount around it.
    assert!(untriggered(&[root, auto], &[auto]));
    // What was mounted on a triggered one (or any mount root), and a plain
    // directory.
    assert!(!untriggered(&[root, auto], &[root]));
    assert!(!untriggered(&[root, auto], &[root, auto]));
    assert!(!untriggered(&[root, auto], &[]));
    // Where the mask vouches for no mount root, the attribute decides.
    assert!(untriggered(&[auto], &[auto]));
    assert!(!untriggered(&[auto], &[]));
}

#[test]
fn p5_walk_06_linux_an_automount_attribute_is_read_without_the_mask() {
    // SAFETY: statx is plain data; all zeros is a valid value.
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    stx.stx_mode = u16::try_from(libc::S_IFDIR).unwrap();
    let bit = |b: libc::c_int| u64::from(b.cast_unsigned());
    let read = |vouched: &[libc::c_int], set: &[libc::c_int]| {
        let mut stx = stx;
        for &b in vouched {
            stx.stx_attributes_mask |= bit(b);
        }
        for &b in set {
            stx.stx_attributes |= bit(b);
        }
        let entry = super::statx::entry(NameRef::from("d"), &stx, crate::Attrs::Basic);
        let untriggered = LinuxProvider::default().untriggered_automount(&entry);
        (entry.boundary, untriggered)
    };
    let (root, auto) = (libc::STATX_ATTR_MOUNT_ROOT, libc::STATX_ATTR_AUTOMOUNT);
    let point = (crate::Boundary::Mount, true);
    let plain = (crate::Boundary::None, false);
    // Linux 5.8 to 5.12 sets the automount bit and vouches for the mount
    // root's alone; 4.11 to 5.7, for neither. A kernel that does not know
    // the bit never sets it, so a set one is a point whatever the mask says.
    assert_eq!(read(&[root], &[auto]), point);
    assert_eq!(read(&[], &[auto]), point);
    // An unset bit, unvouched, is a plain directory as before; a mount root
    // is the root of what was mounted.
    assert_eq!(read(&[root], &[]), plain);
    assert_eq!(read(&[], &[]), plain);
    assert_eq!(read(&[root], &[root]), (crate::Boundary::Mount, false));
}

#[test]
fn p5_walk_04_listing_is_timed_apart_from_statx() {
    let env = TestEnv::new();
    let root = env.fixtures().case_root("wide-directory");
    let mut opts = WalkOptions {
        threads: 4,
        ..WalkOptions::default()
    };
    let summary = walk_with(&LinuxProvider::new(), &root, &opts, |_| {}).unwrap();
    assert_eq!(summary.phases, None, "a default walk reads no clock");
    assert!(summary.workers.is_empty());

    opts.counters = Counters::Listing;
    let summary = walk_with(&LinuxProvider::new(), &root, &opts, |_| {}).unwrap();
    let phases = summary.phases.expect("Linux times listing apart");
    assert!(phases.listing > Duration::ZERO, "{phases:?}");
    assert!(phases.stat > Duration::ZERO, "{phases:?}");
    assert!(
        summary.workers.is_empty(),
        "-v's counters leave the workers out"
    );

    opts.counters = Counters::Workers;
    let summary = walk_with(&LinuxProvider::new(), &root, &opts, |_| {}).unwrap();
    let phases = summary.phases.expect("Linux times listing apart");
    assert_eq!(summary.workers.len(), 4);
    let delivered: u64 = summary.workers.iter().map(|w| w.entries).sum();
    assert_eq!(delivered, 100_000, "every file; the walk reads the root");
    // Both are timed inside the reads that the busy time covers.
    let busy: Duration = summary.workers.iter().map(|w| w.busy).sum();
    assert!(
        phases.listing + phases.stat <= busy,
        "{phases:?} > {busy:?}"
    );
}

#[test]
fn p5_walk_01_linux_keeps_no_fsevents_history() {
    let env = TestEnv::new();
    assert_eq!(crate::fsevents::current_event_id(), None);
    let mut volumes = Vec::new();
    crate::walk(env.root(), &WalkOptions::default(), |event| {
        if let ScanEvent::Volume(volume) = event {
            volumes.push(volume);
        }
    })
    .unwrap();
    assert!(!volumes.is_empty());
    for volume in &volumes {
        assert_eq!(volume.fsevents, None, "{volume:?}");
        assert_eq!(crate::fsevents::volume_uuid(volume.dev), None);
    }
    let mark = crate::FsEventsMark {
        uuid: "8332A5A0-3024-4BB2-AB99-D8AB8FC0AECC".to_owned(),
        event_id: 1,
        os_build: "25G332".to_owned(),
    };
    let error = crate::fsevents::replay(
        volumes[0].dev,
        &mark,
        env.root(),
        crate::fsevents::REPLAY_TIMEOUT,
    )
    .unwrap_err();
    assert!(
        matches!(error, crate::FsEventsError::Unsupported),
        "{error}"
    );
    // No check failed: a rescan here is a full scan without a reason.
    assert_eq!(error.fallback(), None);
}

/// P5-CORE-10: `clean`'s mount points on the test's own entries and on
/// `/proc`, whatever the kernel answers: with `statx`'s mount-root
/// attribute, with neither it nor file handles (the mount table), and with
/// nothing at all, where the device decides.
#[test]
fn p5_core_10_linux_a_plain_entry_is_no_mount_point_and_proc_is_one() {
    use crate::platform::posix::unlink::hook;

    let env = TestEnv::new();
    let dir = fs::canonicalize(env.tmp_dir()).unwrap();
    fs::create_dir(dir.join("sub")).unwrap();
    fs::write(dir.join("file"), b"x").unwrap();
    let kernels = [
        hook::Kernel::default(),
        hook::Kernel {
            no_mount_root: true,
            no_handles: true,
            ..hook::Kernel::default()
        },
        hook::Kernel {
            no_mount_root: true,
            no_handles: true,
            no_mount_table: true,
            ..hook::Kernel::default()
        },
    ];
    for kernel in kernels {
        let _kernel = hook::as_kernel(kernel);
        for (path, expected) in [
            (dir.join("sub"), false),
            (dir.join("file"), false),
            (PathBuf::from("/proc"), true),
        ] {
            let meta = fs::symlink_metadata(&path).unwrap();
            assert_eq!(
                super::mount_point(&path, &meta),
                expected,
                "{kernel:?}: {}",
                path.display()
            );
        }
    }
}

/// Linux's raw disks, by the number alone: nothing is opened, and no node
/// need exist. Minors past 255 are kept apart from the major in the number.
#[test]
fn p5_sec_09_a_raw_disk_is_the_raw_driver_scsi_generic_or_mtd_by_its_major() {
    for major in [162, 21, 90] {
        for minor in [0, 1, 255, 256, 1 << 19] {
            let rdev = libc::makedev(major, minor);
            assert!(crate::raw_disk(rdev).unwrap(), "{major}:{minor}");
        }
    }
    // Their neighbours, a virtual console, `/dev/tty`, a pty, `/dev/null`.
    for (major, minor) in [
        (161, 0),
        (163, 0),
        (20, 0),
        (22, 0),
        (89, 0),
        (91, 0),
        (4, 1),
        (5, 0),
        (136, 0),
        (1, 3),
    ] {
        let rdev = libc::makedev(major, minor);
        assert!(!crate::raw_disk(rdev).unwrap(), "{major}:{minor}");
    }
    // And the devices here a stat reads, opening none of them.
    for name in ["/dev/null", "/dev/zero", "/dev/tty"] {
        let rdev = fs::metadata(name).unwrap().rdev();
        assert!(!crate::raw_disk(rdev).unwrap(), "{name}");
    }
}
