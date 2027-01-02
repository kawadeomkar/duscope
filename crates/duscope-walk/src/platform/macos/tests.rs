//! P1-WALK-03: the macOS provider against `lstat`, its stat queue against
//! its bulk reads, and the record decoder on hand-packed records; P5-CORE-11:
//! the files the scanning user holds open for writing.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::os::fd::{AsFd, AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;

use super::bulk::{self, Decoded, Outcome, Probe, Request};
use super::{MacProvider, ffi, stat};
use crate::platform::posix;
use crate::{
    Boundary, DirHandle, Entry, Flags, Kind, Provider, ScanEvent, Share, WalkOptions, walk_with,
};

/// A clock on which every bulk refill waits on I/O: each reading moves the
/// wall clock 10 ms and the CPU clock 1 µs.
pub(super) struct Waiting;

static TICKS: AtomicU64 = AtomicU64::new(1);
static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

impl bulk::Clock for Waiting {
    fn cpu(&self) -> Option<Duration> {
        Some(Duration::from_micros(TICKS.fetch_add(1, Ordering::Relaxed)))
    }

    fn now(&self) -> Instant {
        *EPOCH + Duration::from_millis(10 * TICKS.fetch_add(1, Ordering::Relaxed))
    }
}

/// Every entry of a walk by its path, and the sorted paths of the
/// directories that closed with an error.
fn walk_paths(
    provider: &MacProvider,
    root: &Path,
    opts: &WalkOptions,
) -> (BTreeMap<PathBuf, Entry>, Vec<PathBuf>) {
    let mut dirs: BTreeMap<crate::DirId, PathBuf> = BTreeMap::new();
    let mut entries = BTreeMap::new();
    let mut unreadable = Vec::new();
    walk_with(provider, root, opts, |event| match event {
        ScanEvent::Entry(entry) => {
            let path = if entry.dir == Some(crate::DirId::ROOT) {
                root.to_owned()
            } else {
                dirs[&entry.parent].join(entry.name.as_os_str())
            };
            if let Some(id) = entry.dir {
                dirs.insert(id, path.clone());
            }
            entries.insert(path, entry);
        }
        ScanEvent::DirClosed {
            dir,
            errno: Some(_),
        } => unreadable.push(dirs[&dir].clone()),
        _ => {}
    })
    .unwrap();
    // Directories close in the order the workers finish them.
    unreadable.sort();
    (entries, unreadable)
}

fn lstat(path: &Path) -> libc::stat {
    posix::lstat(&CString::new(path.as_os_str().as_bytes()).unwrap()).unwrap()
}

#[test]
fn p1_walk_03_every_entry_matches_lstat() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let (entries, _) = walk_paths(&MacProvider::new(), &root, &WalkOptions::default());
    assert!(
        entries.len() > 100_000,
        "the fixture tree was walked: {}",
        entries.len()
    );
    for (path, entry) in &entries {
        let st = lstat(path);
        let kind = super::stat::from_stat(entry.name.clone(), &st, crate::Attrs::Basic).kind;
        assert_eq!(entry.kind, kind, "{path:?}");
        let allocated = match kind {
            Kind::Socket | Kind::Fifo | Kind::Char | Kind::Block => 0,
            _ => u64::try_from(st.st_blocks).unwrap() * 512,
        };
        assert_eq!(entry.allocated, allocated, "allocated {path:?}");
        assert_eq!(
            entry.apparent,
            u64::try_from(st.st_size).unwrap(),
            "apparent {path:?}"
        );
        let ns = |s: i64, n: i64| s * 1_000_000_000 + n;
        assert_eq!(
            entry.mtime_ns,
            ns(st.st_mtime, st.st_mtime_nsec),
            "mtime {path:?}"
        );
        assert_eq!(
            entry.ctime_ns,
            ns(st.st_ctime, st.st_ctime_nsec),
            "ctime {path:?}"
        );
        assert_eq!(entry.dev, bulk::dev(st.st_dev), "dev {path:?}");
        assert_eq!(
            entry.mnt_id, entry.dev,
            "a volume is named by its device: {path:?}"
        );
        assert_eq!(entry.ino, st.st_ino, "ino {path:?}");
        if kind != Kind::Dir {
            assert_eq!(entry.nlink, u32::from(st.st_nlink), "nlink {path:?}");
        }
        assert_eq!(
            entry.flags.contains(Flags::DATALESS),
            st.st_flags & ffi::SF_DATALESS != 0,
            "{path:?}"
        );
        assert_eq!(entry.boundary, Boundary::None, "{path:?}");
    }
}

/// The walk of the fixture tree read by bulk reads and by `queued`, which
/// sends some or all directories through the stat queue: both must find the
/// same entries.
fn same_as_bulk_reads(queued: &MacProvider) {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let opts = WalkOptions {
        threads: 4,
        ..WalkOptions::default()
    };
    let (bulk, bulk_unreadable) = walk_paths(&MacProvider::new(), &root, &opts);
    let (queue, queue_unreadable) = walk_paths(queued, &root, &opts);
    if env.fixtures().unreadable_effective() {
        assert_eq!(
            bulk_unreadable.len(),
            2,
            "closed/ and empty-closed/: {bulk_unreadable:?}"
        );
    }
    assert_eq!(bulk.len(), queue.len());
    // Directory ids follow the order the workers found directories in. The
    // fallback provider reports a directory's st_nlink, which counts its
    // subdirectories; ATTR_DIR_LINKCOUNT does not.
    let unnumbered = |entry: &Entry| {
        let mut entry = Entry {
            parent: crate::DirId::ROOT,
            dir: entry.dir.map(|_| crate::DirId::ROOT),
            ..entry.clone()
        };
        if queued.pretend == Some(Outcome::Unsupported) {
            if entry.kind == Kind::Dir {
                entry.nlink = 0;
            }
            // The fallback reads no clone ids or extended flags.
            entry
                .flags
                .remove(Flags::SPARSE | Flags::PURGEABLE | Flags::MAY_SHARE | Flags::SHARES_ALL);
            if matches!(entry.share, Share::Clone(_) | Share::MayShare) {
                entry.share = if entry.nlink > 1 {
                    Share::Hardlink
                } else {
                    Share::None
                };
            }
        }
        entry
    };
    for (path, entry) in &bulk {
        assert_eq!(
            Some(unnumbered(entry)),
            queue.get(path).map(unnumbered),
            "{path:?}"
        );
    }
    assert_eq!(bulk_unreadable, queue_unreadable);
}

/// The fixture tree read as if every directory's bulk read had answered
/// `pretend`: through the stat queue for `IoBound`, through the fallback
/// provider for `Unsupported` (`ENOTSUP`).
fn same_through_the_stat_queue(pretend: Outcome) {
    same_as_bulk_reads(&MacProvider {
        pretend: Some(pretend),
        ..MacProvider::default()
    });
}

#[test]
fn p1_walk_03_the_stat_queue_reads_what_bulk_reads_read() {
    same_through_the_stat_queue(Outcome::IoBound);
}

#[test]
fn p1_walk_03_enotsup_rereads_the_directory_through_the_fallback() {
    same_through_the_stat_queue(Outcome::Unsupported);
}

#[test]
fn p1_walk_03_an_io_bound_directory_keeps_its_probed_entries() {
    // Every directory of two refills or more switches after its second;
    // the entries those refills decoded stay, the rest go to the queue,
    // and nothing is read twice or missed.
    let provider = MacProvider {
        waiting: true,
        ..MacProvider::default()
    };
    same_as_bulk_reads(&provider);
    assert!(
        provider.switched.load(Ordering::Relaxed) > 0,
        "the probe never switched"
    );
}

#[test]
fn p1_walk_03_a_record_without_a_name_is_an_error() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let fd = posix::open_dir(&root).unwrap();
    let dir = DirHandle::detached(&root, 0);
    let (mut out, mut errs) = (Vec::new(), Vec::new());
    let mut single = ffi::AttrBuf::new(stat::BUFFER_BYTES);
    super::take(
        &dir,
        fd.as_fd(),
        &WalkOptions::default(),
        &mut single,
        Decoded::Nameless,
        &mut out,
        &mut errs,
    );
    assert!(out.is_empty());
    assert_eq!(errs.len(), 1);
    assert_eq!(errs[0].errno, crate::EIO);
    assert!(errs[0].name.as_bytes().is_empty());
}

#[test]
fn p1_walk_03_unsupported_errors_are_recognised() {
    for errno in [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL, libc::ENOSYS] {
        assert!(
            bulk::unsupported(&std::io::Error::from_raw_os_error(errno)),
            "{errno}"
        );
    }
    for errno in [libc::EACCES, libc::ENOENT, libc::EIO] {
        assert!(
            !bulk::unsupported(&std::io::Error::from_raw_os_error(errno)),
            "{errno}"
        );
    }
}

#[test]
fn p1_walk_03_dataless_files_are_never_materialised() {
    let _ = MacProvider::new();
    assert_eq!(
        ffi::dataless_policy().unwrap(),
        ffi::IOPOL_MATERIALIZE_DATALESS_FILES_OFF
    );
    // An evicted iCloud file, as a bulk read reports it: its logical length
    // and no blocks. The entry comes from the record alone, flagged dataless.
    let request = Request::bulk(&WalkOptions::default());
    let record = Packed::file(b"report.pdf", 1 << 20, 0)
        .flags(ffi::SF_DATALESS)
        .bytes(&request);
    let Decoded::Entry(entry) = bulk::parse(&record, &request).unwrap().decode(&request) else {
        panic!("a complete record decodes to an entry");
    };
    assert_eq!((entry.apparent, entry.allocated), (1 << 20, 0));
    assert!(entry.flags.contains(Flags::DATALESS));
}

#[test]
fn p1_walk_03_records_decode_to_entries() {
    let request = Request::bulk(&WalkOptions::default());
    let record = Packed::file(b"a.txt", 1000, 4096).links(3).bytes(&request);
    let Decoded::Entry(file) = bulk::parse(&record, &request).unwrap().decode(&request) else {
        panic!("not an entry");
    };
    assert_eq!(file.name.as_bytes(), b"a.txt");
    assert_eq!(
        (file.kind, file.apparent, file.allocated, file.nlink),
        (Kind::File, 1000, 4096, 3)
    );
    assert_eq!(file.share, crate::Share::Hardlink);
    assert_eq!(
        (file.mtime_ns, file.ctime_ns),
        (1_500_000_000_000_000_007, -1_000_000_001)
    );
    assert_eq!((file.dev, file.ino), (u64::MAX, 77));

    // Allocation rounds up to whole 512-byte blocks, as st_blocks does.
    let record = Packed::file(b"odd", 10, 700).bytes(&request);
    let Decoded::Entry(odd) = bulk::parse(&record, &request).unwrap().decode(&request) else {
        panic!("not an entry");
    };
    assert_eq!(odd.allocated, 1024);

    let record = Packed::dir(b"sub", 0).bytes(&request);
    let Decoded::Entry(dir) = bulk::parse(&record, &request).unwrap().decode(&request) else {
        panic!("not an entry");
    };
    assert_eq!(
        (dir.kind, dir.apparent, dir.allocated, dir.share),
        (Kind::Dir, 96, 0, crate::Share::None)
    );

    let record = Packed::dir(b"mnt", libc::DIR_MNTSTATUS_MNTPOINT).bytes(&request);
    assert!(matches!(
        bulk::parse(&record, &request).unwrap().decode(&request),
        Decoded::Restat(name, Some(Boundary::Mount)) if name.as_bytes() == b"mnt"
    ));

    let record = Packed::file(b"gone", 0, 0)
        .error(libc::ENOENT)
        .bytes(&request);
    assert!(matches!(
        bulk::parse(&record, &request).unwrap().decode(&request),
        Decoded::Error(name, libc::ENOENT) if name.as_bytes() == b"gone"
    ));

    // A filesystem that leaves out the allocation: read again by name.
    let record = Packed::file(b"partial", 1, 1)
        .without_file(libc::ATTR_FILE_ALLOCSIZE)
        .bytes(&request);
    assert!(matches!(
        bulk::parse(&record, &request).unwrap().decode(&request),
        Decoded::Restat(_, None)
    ));

    // A filesystem that leaves ATTR_CMN_ERROR out of an error-free record.
    let record = Packed::file(b"plain", 5, 512)
        .no_error_field()
        .bytes(&request);
    let Decoded::Entry(plain) = bulk::parse(&record, &request).unwrap().decode(&request) else {
        panic!("not an entry");
    };
    assert_eq!((plain.apparent, plain.allocated), (5, 512));

    // Cut short: no record.
    let record = Packed::file(b"short", 1, 1).bytes(&request);
    assert!(bulk::parse(&record[..40], &request).is_none());
}

#[test]
fn p1_walk_03_the_probe_needs_two_waiting_refills() {
    let ms = Duration::from_millis;
    let mut probe = Probe::default();
    assert!(!probe.sample(Some(ms(1)), ms(10)));
    assert!(probe.sample(Some(ms(2)), ms(10)));

    // A refill that ran on the CPU ends the probe.
    let mut probe = Probe::default();
    assert!(!probe.sample(Some(ms(9)), ms(10)));
    assert!(!probe.active());
    assert!(!probe.sample(Some(ms(1)), ms(10)));

    // So does a clock that cannot be read or reads zero.
    for cpu in [None, Some(Duration::ZERO)] {
        let mut probe = Probe::default();
        assert!(!probe.sample(cpu, ms(10)));
        assert!(!probe.active());
    }
}

#[test]
fn p1_walk_03_the_root_is_read_by_path() {
    let env = TestEnv::new();
    let root = env.fixtures().case_root("special-files");
    let provider = MacProvider::new();
    let opts = WalkOptions::default();
    let entry = crate::Provider::root(&provider, &root, &opts).unwrap();
    assert_eq!(entry.kind, Kind::Dir);
    assert_eq!(entry.name.as_os_str(), root.file_name().unwrap());
    assert_eq!(entry.ino, lstat(&root).st_ino);
    let slash = crate::Provider::root(&provider, Path::new("/"), &opts).unwrap();
    assert_eq!(slash.name.as_bytes(), b"/");
}

#[test]
fn p1_walk_03_the_volume_comes_from_statfs() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let volume = crate::Provider::volume(&MacProvider::new(), &root).unwrap();
    assert_eq!(volume.dev, bulk::dev(lstat(&root).st_dev));
    assert!(volume.total_bytes >= volume.free_bytes && volume.free_bytes > 0);
    assert!(!volume.fs_type.is_empty() && volume.fs_type == volume.fs_type.to_lowercase());
    // The fixture tree may sit behind a firmlink (/Users is one), so its
    // path need not start with the mount point.
    assert!(volume.mount_point.is_absolute());
}

/// A record packed the way `getattrlistbulk` packs it for `Request::bulk`
/// under `FSOPT_PACK_INVAL_ATTRS`.
struct Packed {
    name: &'static [u8],
    objtype: u32,
    error: u32,
    flags: u32,
    links: u32,
    mount_status: u32,
    alloc: u64,
    len: u64,
    missing_file: libc::attrgroup_t,
    /// Leave `ATTR_CMN_ERROR` out of an error-free record's returned set,
    /// as a filesystem may; the kernels tested return it with a zero value.
    no_error_field: bool,
}

impl Packed {
    fn file(name: &'static [u8], len: u64, alloc: u64) -> Packed {
        Packed {
            name,
            objtype: ffi::VREG,
            error: 0,
            flags: 0,
            links: 1,
            mount_status: 0,
            alloc,
            len,
            missing_file: 0,
            no_error_field: false,
        }
    }

    fn dir(name: &'static [u8], mount_status: u32) -> Packed {
        Packed {
            objtype: ffi::VDIR,
            mount_status,
            len: 96,
            ..Packed::file(name, 0, 0)
        }
    }

    fn flags(mut self, flags: u32) -> Packed {
        self.flags = flags;
        self
    }

    fn links(mut self, links: u32) -> Packed {
        self.links = links;
        self
    }

    fn error(mut self, errno: i32) -> Packed {
        self.error = u32::try_from(errno).unwrap();
        self
    }

    fn no_error_field(mut self) -> Packed {
        self.no_error_field = true;
        self
    }

    fn without_file(mut self, attrs: libc::attrgroup_t) -> Packed {
        self.missing_file = attrs;
        self
    }

    fn bytes(&self, request: &Request) -> Vec<u8> {
        let attrs = &request.attrs;
        let dir = self.objtype == ffi::VDIR;
        let error_field = self.error != 0 || !self.no_error_field;
        let common = if error_field {
            attrs.commonattr | ffi::ATTR_CMN_ERROR
        } else {
            attrs.commonattr & !ffi::ATTR_CMN_ERROR
        };
        let returned = [
            common,
            0,
            if dir { attrs.dirattr } else { 0 },
            if dir {
                0
            } else {
                attrs.fileattr & !self.missing_file
            },
            attrs.forkattr,
        ];
        let mut fixed = Vec::new();
        for group in returned {
            fixed.extend(group.to_ne_bytes());
        }
        if error_field {
            fixed.extend(self.error.to_ne_bytes());
        }
        // The name's attrreference; its offset is patched below.
        let name_ref = fixed.len();
        fixed.extend([0u8; 8]);
        if self.error != 0 {
            // An error record may end after the name.
            return self.finish(fixed, name_ref);
        }
        fixed.extend((-1i32).to_ne_bytes()); // dev: -1 sign-extends to u64::MAX
        fixed.extend(self.objtype.to_ne_bytes());
        fixed.extend(1_500_000_000i64.to_ne_bytes()); // mtime
        fixed.extend(7i64.to_ne_bytes());
        fixed.extend((-1i64).to_ne_bytes()); // ctime: before 1970
        fixed.extend((-1i64).to_ne_bytes());
        fixed.extend(self.flags.to_ne_bytes());
        fixed.extend(77u64.to_ne_bytes()); // ino
        if self.error == 0 {
            if dir {
                fixed.extend(self.links.to_ne_bytes());
                fixed.extend(self.mount_status.to_ne_bytes());
                fixed.extend(self.alloc.to_ne_bytes());
                fixed.extend(self.len.to_ne_bytes());
            } else {
                fixed.extend(self.links.to_ne_bytes());
                fixed.extend(self.alloc.to_ne_bytes());
                fixed.extend(self.len.to_ne_bytes());
            }
            if attrs.forkattr != 0 {
                fixed.extend(0u64.to_ne_bytes());
                fixed.extend(0u64.to_ne_bytes());
            }
        }
        self.finish(fixed, name_ref)
    }

    /// Appends the name, pads to 8 bytes and prepends the length.
    fn finish(&self, mut fixed: Vec<u8>, name_ref: usize) -> Vec<u8> {
        // The length comes first; the reference's offset counts from itself.
        let name_at = 4 + fixed.len();
        let offset = i32::try_from(name_at - (4 + name_ref)).unwrap();
        let name_len = u32::try_from(self.name.len() + 1).unwrap();
        fixed[name_ref..name_ref + 4].copy_from_slice(&offset.to_ne_bytes());
        fixed[name_ref + 4..name_ref + 8].copy_from_slice(&name_len.to_ne_bytes());
        fixed.extend(self.name);
        fixed.push(0);
        while (fixed.len() + 4) % 8 != 0 {
            fixed.push(0);
        }
        let mut record = u32::try_from(fixed.len() + 4)
            .unwrap()
            .to_ne_bytes()
            .to_vec();
        record.extend(fixed);
        record
    }
}

#[test]
fn p1_walk_03_an_unsearchable_directory_lists_its_children_as_errors() {
    let env = TestEnv::new();
    if !env.fixtures().unreadable_effective() {
        return;
    }
    let root = env.fixtures().case_root("permissions");
    let mut errors = Vec::new();
    let mut closed_with = Vec::new();
    walk_with(
        &MacProvider::new(),
        &root,
        &WalkOptions::default(),
        |event| match event {
            ScanEvent::Error(error) => errors.push((error.name.as_bytes().to_vec(), error.errno)),
            ScanEvent::DirClosed {
                errno: Some(errno), ..
            } => closed_with.push(errno),
            _ => {}
        },
    )
    .unwrap();
    errors.sort();
    let eacces = |name: &[u8]| (name.to_vec(), libc::EACCES);
    assert_eq!(
        errors,
        [eacces(b"x.txt"), eacces(b"y.txt"), eacces(b"z.txt")]
    );
    // empty-closed/ (mode 000) cannot be opened at all.
    assert_eq!(closed_with, [libc::EACCES]);
}

/// Counts the calls the wrapped provider makes on the walk's threads:
/// (bulk reads, reads of one entry, other calls).
struct Counting<'a> {
    inner: &'a MacProvider,
    calls: std::sync::Mutex<(usize, usize, usize)>,
}

impl Counting<'_> {
    fn count<T>(&self, call: impl FnOnce() -> T) -> T {
        let before = posix::calls::now();
        let result = call();
        let after = posix::calls::now();
        let mut calls = self.calls.lock().unwrap();
        calls.0 += after.0 - before.0;
        calls.1 += after.1 - before.1;
        calls.2 += after.2 - before.2;
        result
    }
}

impl crate::Provider for Counting<'_> {
    fn read_dir(
        &self,
        dir: &crate::DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<crate::ScanError>,
    ) -> std::io::Result<()> {
        self.count(|| self.inner.read_dir(dir, opts, out, errs))
    }

    fn read_dir_split(
        &self,
        dir: &crate::DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<crate::ScanError>,
        later: &mut Vec<crate::NameRef>,
    ) -> std::io::Result<()> {
        self.count(|| self.inner.read_dir_split(dir, opts, out, errs, later))
    }

    fn stat_names(
        &self,
        dir: &crate::DirHandle,
        names: &[crate::NameRef],
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<crate::ScanError>,
    ) -> std::io::Result<()> {
        self.count(|| self.inner.stat_names(dir, names, opts, out, errs))
    }

    fn volume(&self, path: &Path) -> std::io::Result<crate::VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> std::io::Result<Entry> {
        self.count(|| self.inner.root(path, opts))
    }
}

#[test]
fn p1_walk_05_full_attrs_match_lstat() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let opts = WalkOptions {
        attrs: crate::Attrs::Full,
        ..WalkOptions::default()
    };
    let (entries, _) = walk_paths(&MacProvider::new(), &root, &opts);
    let ns = |s: i64, n: i64| s * 1_000_000_000 + n;
    for (path, entry) in &entries {
        let st = lstat(path);
        let full = entry
            .full
            .unwrap_or_else(|| panic!("no full attributes: {path:?}"));
        assert_eq!(full.mode, u32::from(st.st_mode), "mode {path:?}");
        assert_eq!(
            (full.uid, full.gid),
            (st.st_uid, st.st_gid),
            "owner {path:?}"
        );
        assert_eq!(
            full.atime_ns,
            ns(st.st_atime, st.st_atime_nsec),
            "atime {path:?}"
        );
        assert_eq!(
            full.btime_ns,
            Some(ns(st.st_birthtime, st.st_birthtime_nsec)),
            "btime {path:?}"
        );
    }
    let (basic, _) = walk_paths(&MacProvider::new(), &root, &WalkOptions::default());
    assert!(basic.values().all(|entry| entry.full.is_none()));
}

#[test]
fn p1_walk_05_full_attrs_add_no_calls_per_entry() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let count = |attrs| {
        let provider = Counting {
            inner: &MacProvider::new(),
            calls: std::sync::Mutex::new((0, 0, 0)),
        };
        // One worker: the probe, which can send a directory to the stat
        // queue depending on how busy the machine is, runs only with more.
        let opts = WalkOptions {
            attrs,
            threads: 1,
            ..WalkOptions::default()
        };
        walk_with(&provider, &root, &opts, |_| {}).unwrap();
        provider.calls.into_inner().unwrap()
    };
    let (basic_bulk, basic_entry, basic_other) = count(crate::Attrs::Basic);
    let (full_bulk, full_entry, full_other) = count(crate::Attrs::Full);
    // The same reads of single entries (the root, mount points, records
    // that lack an attribute) and the same opens. Records grow by 44 bytes
    // under --attrs full, so a big directory takes a few more refills of
    // the same 64 KiB buffer: 0.4% more on the fixture tree, bounded here
    // at 5%, which no call per entry could stay under.
    assert_eq!(full_entry, basic_entry);
    assert_eq!(full_other, basic_other);
    assert!(
        basic_bulk <= full_bulk && full_bulk * 100 <= basic_bulk * 105,
        "bulk reads: {basic_bulk} basic, {full_bulk} full"
    );
}

#[test]
fn p1_walk_07_clones_carry_equal_clone_ids() {
    let env = TestEnv::new();
    if !env.fixtures().built("clones") {
        duscope_testkit::skip("the clones case was not built: the fixture tree is not on APFS");
        return;
    }
    let root = env.fixtures().case_root("clones");
    let (entries, _) = walk_paths(&MacProvider::new(), &root, &WalkOptions::default());
    let share = |rel: &str| entries[&root.join(rel)].share;
    let Share::Clone(id) = share("original.img") else {
        panic!("not a clone: {:?}", share("original.img"));
    };
    assert_eq!(share("clone-1.img"), Share::Clone(id));
    assert_eq!(share("nested/clone-2.img"), Share::Clone(id));
    for rel in ["original.img", "clone-1.img", "nested/clone-2.img"] {
        assert!(
            entries[&root.join(rel)].flags.contains(Flags::MAY_SHARE),
            "{rel}"
        );
    }

    // Without --clones the attributes are not asked for.
    let opts = WalkOptions {
        clones: false,
        ..WalkOptions::default()
    };
    let (plain, _) = walk_paths(&MacProvider::new(), &root, &opts);
    let original = &plain[&root.join("original.img")];
    assert_eq!(original.share, Share::None);
    assert!(!original.flags.contains(Flags::MAY_SHARE));
}

#[test]
fn p1_walk_07_storage_flags_follow_the_filesystem() {
    let env = TestEnv::new();
    let fixtures = env.fixtures();
    let (entries, _) = walk_paths(
        &MacProvider::new(),
        &fixtures.root(),
        &WalkOptions::default(),
    );
    if fixtures.built("compressed") {
        let file = &entries[&fixtures.case_root("compressed").join("text-1m.txt")];
        assert!(file.flags.contains(Flags::COMPRESSED), "{:?}", file.flags);
    } else {
        duscope_testkit::skip("the compressed case was not built, so COMPRESSED is unchecked");
    }
    if fixtures.built("sparse") {
        let file = &entries[&fixtures.case_root("sparse").join("hole-only.bin")];
        assert!(file.flags.contains(Flags::SPARSE), "{:?}", file.flags);
    } else {
        duscope_testkit::skip("the sparse case was not built, so SPARSE is unchecked");
    }
    // Each flag agrees with st_flags, where stat reports it.
    for (path, entry) in &entries {
        let st = lstat(path);
        assert_eq!(
            entry.flags.contains(Flags::COMPRESSED),
            st.st_flags & libc::UF_COMPRESSED != 0,
            "{path:?}"
        );
    }
}

#[test]
fn p1_walk_07_apfs_has_clone_ids() {
    let env = TestEnv::new();
    let root = env.fixtures().root();
    let summary = walk_with(&MacProvider::new(), &root, &WalkOptions::default(), |_| {}).unwrap();
    let apfs = volume_of(&root).fs_type == "apfs";
    assert_eq!(summary.clones_unavailable, !apfs);
    let opts = WalkOptions {
        clones: false,
        ..WalkOptions::default()
    };
    let summary = walk_with(&MacProvider::new(), &root, &opts, |_| {}).unwrap();
    assert!(!summary.clones_unavailable, "only asked of --clones");
}

fn volume_of(path: &Path) -> crate::VolumeInfo {
    crate::Provider::volume(&MacProvider::new(), path).unwrap()
}

/// The entries of one directory, read by the provider.
fn read_one(path: &str, depth: u32) -> Vec<Entry> {
    let dir = crate::DirHandle::detached(path, depth);
    let (mut out, mut errs) = (Vec::new(), Vec::new());
    crate::Provider::read_dir(
        &MacProvider::new(),
        &dir,
        &WalkOptions::default(),
        &mut out,
        &mut errs,
    )
    .unwrap();
    out
}

#[test]
fn p1_walk_07_firmlinks_carry_the_firmlink_boundary() {
    let firmlinks = super::firmlinks();
    if firmlinks.is_empty() {
        duscope_testkit::skip("this system has no firmlinks");
        return;
    }
    let slash = read_one("/", 0);
    let users = slash
        .iter()
        .find(|e| e.name.as_bytes() == b"Users")
        .unwrap();
    assert_eq!(users.boundary, Boundary::Firmlink);
    assert_eq!(users.kind, Kind::Dir);
    // Read by name, the firmlink is the directory it shows: on the Data
    // volume, not the System volume holding /.
    assert_eq!(users.dev, bulk::dev(lstat(Path::new("/Users")).st_dev));
    assert_eq!(Some(users.dev), super::data_volume());
    let system = slash
        .iter()
        .find(|e| e.name.as_bytes() == b"System")
        .unwrap();
    assert_eq!(system.boundary, Boundary::None);
}

#[test]
fn p1_walk_07_every_root_enters_the_data_volume_mount() {
    if super::data_volume().is_none() || !Path::new("/System/Volumes/Data").exists() {
        duscope_testkit::skip("this system has no Data volume at /System/Volumes/Data");
        return;
    }
    let provider = MacProvider::new();
    let opts = WalkOptions::default();
    let skip_in = |path: &str, root_depth: u32| {
        // /System/Volumes, read as `path` in a scan rooted `root_depth`
        // levels up.
        let dir = crate::DirHandle::detached(path, root_depth);
        let data = read_one("/System/Volumes", root_depth)
            .into_iter()
            .find(|e| e.name.as_bytes() == b"Data")
            .unwrap();
        assert_eq!(data.boundary, Boundary::Mount);
        crate::Provider::skip(&provider, &dir, &data, &opts)
    };
    let skip = |root_depth| skip_in("/System/Volumes", root_depth);
    // Rooted at /: every firmlink lies under the root, and the mount point
    // is entered too, for what the volume holds outside them; the
    // directories they lead to below it are listed instead.
    assert_eq!(skip(2), None);
    // Rooted at /System/Volumes or /System: the volume is the only way in.
    assert_eq!(skip(0), None);
    assert_eq!(skip(1), None);
    // A root spelled /System/.. is /, decided alike.
    assert_eq!(skip_in("/System/../System/Volumes", 2), None);
}

#[test]
fn p1_walk_07_a_scan_of_system_skips_the_firmlinks_below_it() {
    // A scan rooted at /System enters the Data volume through its mount
    // point, so the firmlinks under /System/Library, which lead into the
    // same volume, are listed but not entered; a scan of / keeps them.
    let Some(caches) = read_one("/System/Library", 1)
        .into_iter()
        .find(|e| e.name.as_bytes() == b"Caches" && e.boundary == Boundary::Firmlink)
    else {
        duscope_testkit::skip("this system has no /System/Library/Caches firmlink");
        return;
    };
    let provider = MacProvider::new();
    let skip = |root_depth| {
        let dir = crate::DirHandle::detached("/System/Library", root_depth);
        crate::Provider::skip(&provider, &dir, &caches, &WalkOptions::default())
    };
    assert_eq!(skip(1), Some(crate::Skip::Firmlinked), "rooted at /System");
    assert_eq!(skip(2), None, "rooted at /");
    assert_eq!(
        skip(0),
        None,
        "rooted at /System/Library: no mount point below"
    );
    // Under -x the mount point is another volume and stays out, so the
    // firmlinks are the way in.
    let dir = crate::DirHandle::detached("/System/Library", 1);
    let opts = WalkOptions {
        one_file_system: true,
        ..WalkOptions::default()
    };
    assert_eq!(crate::Provider::skip(&provider, &dir, &caches, &opts), None);
}

/// The firmlink sources of a table like the system's, none of them read
/// from the disk.
const FIRMLINK_TABLE: [&[u8]; 6] = [
    b"/Applications\tApplications",
    b"/Library\tLibrary",
    b"/System/Library/Caches\tSystem/Library/Caches",
    b"/Users\tUsers",
    b"/private\tprivate",
    b"/usr/local\tusr/local",
];

/// `differs_by` over [`FIRMLINK_TABLE`].
fn differs(root: &str, folder: &str, one_file_system: bool, follow_symlinks: bool) -> bool {
    let table: Vec<super::Firmlink> = FIRMLINK_TABLE
        .into_iter()
        .filter_map(super::Firmlink::parse)
        .collect();
    super::differs_by(
        &table,
        Path::new(root),
        Path::new(folder),
        one_file_system,
        follow_symlinks,
    )
}

#[test]
fn p4_tui_06_the_data_volumes_way_in_differs_between_slash_and_a_folder_that_holds_it() {
    // A scan of / keeps the firmlinks and enters the mount point too, where
    // it lists the directories the firmlinks lead to without entering them;
    // a folder that holds the mount point enters it whole, and skips the
    // firmlinks below it.
    for folder in ["/System", "/System/Volumes", "/System/Volumes/Data"] {
        assert!(differs("/", folder, false, false), "{folder}");
    }
}

#[test]
fn p4_tui_06_the_data_volumes_way_in_differs_between_system_and_a_folder_with_firmlinks() {
    // A scan of /System enters the mount point and skips the firmlinks
    // below it; a scan of /System/Library holds no mount point, so it keeps
    // them, and a firmlink at the folder's own path is entered as its root.
    assert!(differs("/System", "/System/Library", false, false));
    assert!(differs("/System", "/System/Library/Caches", false, false));
}

#[test]
fn p4_tui_06_a_folder_with_no_way_in_below_it_walks_as_its_root_does() {
    // Nothing the firmlink rule decides lies at or below the folder.
    for (root, folder) in [
        ("/", "/Users/a/proj"),
        ("/", "/System/Applications"),
        ("/System", "/System/Applications"),
        ("/System/Volumes/Data", "/System/Volumes/Data/Users"),
        ("/Users", "/Users/a"),
        ("/tree", "/tree/proj"),
    ] {
        assert!(!differs(root, folder, false, false), "{root} {folder}");
    }
}

#[test]
fn p4_tui_06_a_folder_whose_ways_in_are_decided_alike_walks_as_its_root_does() {
    // Each root keeps the firmlinks: /System/Library holds no mount point,
    // and the firmlink at /Users is the folder's own root.
    for (root, folder) in [
        ("/", "/System/Library"),
        ("/", "/usr"),
        ("/", "/Users"),
        ("/", "/System/Library/Caches"),
        // Both roots enter the mount point, and the firmlinks are not below.
        ("/System", "/System/Volumes"),
        ("/System", "/System/Volumes/Data"),
    ] {
        assert!(!differs(root, folder, false, false), "{root} {folder}");
    }
}

#[test]
fn p4_tui_06_under_x_slash_differs_from_the_mount_point_and_the_folders_above_it() {
    // -x keeps the firmlinks in, whatever the root, and the mount point out
    // of every walk that meets it but one of /, which enters it and lists
    // the directories the firmlinks lead to below it.
    assert!(!differs("/System", "/System/Library", true, false));
    for folder in ["/System", "/System/Volumes"] {
        assert!(differs("/", folder, true, false), "{folder}");
    }
    // A scan of the mount point itself enters what -x left out.
    assert!(differs("/", "/System/Volumes/Data", true, false));
}

#[test]
fn p4_tui_06_a_followed_link_can_meet_a_way_in_anywhere() {
    // A link followed out of the folder can lead to either way in, which
    // the two roots decide differently.
    assert!(differs("/", "/Users/a/proj", false, true));
    // Two roots above neither way in decide them alike.
    assert!(!differs("/tree", "/tree/proj", false, true));
}

#[test]
fn p4_tui_06_no_firmlink_table_means_no_difference() {
    assert!(!super::differs_by(
        &[],
        Path::new("/"),
        Path::new("/System"),
        false,
        false
    ));
}

#[test]
fn p4_tui_06_the_systems_table_decides_the_public_answer() {
    if super::data_volume().is_none() || !Path::new("/System/Volumes/Data").exists() {
        duscope_testkit::skip("this system has no Data volume at /System/Volumes/Data");
        return;
    }
    // Reads /usr/share/firmlinks and stats its paths; nothing is walked.
    let plain = WalkOptions::default();
    let x = WalkOptions {
        one_file_system: true,
        ..WalkOptions::default()
    };
    let answer = |root: &str, folder: &str, opts: &WalkOptions| {
        crate::walk_differs_below(Path::new(root), Path::new(folder), opts)
    };
    assert!(answer("/", "/System", &plain));
    assert!(answer("/", "/System/Volumes", &plain));
    assert!(answer("/System", "/System/Library", &plain));
    assert!(answer("/", "/System", &x));
    assert!(!answer("/", "/System/Library", &plain));
    assert!(!answer("/", "/Users/a/proj", &plain));
}

/// A scan of `/` on the machine running the test: `/Users` is counted once,
/// through its firmlink, and `/System/Volumes/Data` is entered, -x as it
/// is, while the directories the firmlinks lead to below it are listed but
/// not entered. It reads the whole disk, so it runs only with
/// `DUSCOPE_TEST_PLATFORM=1` (`just check-full`).
#[test]
#[ignore = "reads the whole disk; DUSCOPE_TEST_PLATFORM=1"]
fn p1_walk_07_a_scan_of_slash_counts_users_once() {
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none() {
        return;
    }
    let env = TestEnv::new();
    let mut dirs: BTreeMap<crate::DirId, PathBuf> = BTreeMap::new();
    let (mut users, mut under_targets, mut skipped) = (0u64, 0u64, Vec::new());
    let mut seen = std::collections::HashSet::new();
    // What the firmlinks lead to, below the Data volume's mount point.
    let targets: Vec<PathBuf> = super::Layout::system()
        .links
        .iter()
        .map(|link| Path::new(super::DATA_MOUNT).join(&link.target))
        .collect();
    assert!(!targets.is_empty(), "this system has no firmlinks");
    walk_with(
        &MacProvider::new(),
        Path::new("/"),
        // -x, as `du -skx` reads /Users below: no other volume mounted
        // under it is counted on either side.
        &WalkOptions {
            one_file_system: true,
            ..WalkOptions::default()
        },
        |event| match event {
            ScanEvent::Entry(entry) => {
                let path = if entry.dir == Some(crate::DirId::ROOT) {
                    PathBuf::from("/")
                } else {
                    dirs[&entry.parent].join(entry.name.as_os_str())
                };
                if let Some(id) = entry.dir {
                    dirs.insert(id, path.clone());
                }
                let first = entry.kind == Kind::Dir
                    || entry.nlink < 2
                    || seen.insert((entry.dev, entry.ino));
                if path.starts_with("/Users") && first {
                    users += entry.allocated;
                }
                // Path::starts_with compares components: count what lies
                // below a firmlinked directory, not the directory itself.
                if targets
                    .iter()
                    .any(|target| path.starts_with(target) && path != *target)
                {
                    under_targets += 1;
                }
            }
            ScanEvent::Skipped { dir, reason, .. } => skipped.push((dirs[&dir].clone(), reason)),
            _ => {}
        },
    )
    .unwrap();
    assert_eq!(
        under_targets, 0,
        "nothing below a firmlinked directory is read by its second path"
    );
    // The mount point is entered under -x; each firmlinked directory below
    // it is listed, not entered.
    assert!(
        !skipped
            .iter()
            .any(|(path, _)| path == Path::new(super::DATA_MOUNT))
    );
    for target in &targets {
        assert!(
            skipped.contains(&(target.clone(), crate::Skip::Firmlinked)),
            "{}",
            target.display()
        );
    }
    let out = env.command("du").args(["-skx", "/Users"]).output().unwrap();
    let du: u64 = String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let ours = users.div_ceil(1024);
    // /Users changes while it is read; the two agree to within 2%.
    assert!(
        ours.abs_diff(du) * 50 <= du,
        "/Users: {ours} KiB read, du -skx says {du} KiB"
    );
}

#[test]
fn p1_walk_06_mount_classes() {
    use super::volume::class;
    use crate::VolumeClass;
    assert_eq!(class("apfs"), VolumeClass::Local);
    assert_eq!(class("devfs"), VolumeClass::Kernel);
    assert_eq!(class("smbfs"), VolumeClass::Network);
    assert_eq!(class("autofs"), VolumeClass::Network);
    assert_eq!(class("macfuse"), VolumeClass::Network);
    assert_eq!(class("exfat"), VolumeClass::Foreign);
    assert_eq!(class("cd9660"), VolumeClass::ReadOnlyImage);
}

#[test]
fn p1_walk_06_mount_info_reads_the_mount_table() {
    // The boot volume is mounted at /; its record comes from getfsstat.
    let dev = |path: &str| {
        crate::Provider::root(
            &MacProvider::new(),
            Path::new(path),
            &WalkOptions::default(),
        )
        .unwrap()
        .dev
    };
    let info = super::volume::mount_info(Path::new("/"), dev("/")).unwrap();
    assert_eq!(info.mount_point, Path::new("/"));
    assert_eq!(info.class, crate::VolumeClass::Local);
    assert!(
        info.total_bytes > 0,
        "MNT_NOWAIT still gives the cached sizes"
    );
}

#[test]
fn p1_walk_06_a_mount_reached_by_another_path_is_found_by_its_device() {
    // The Data volume's mount point spelled through `..`: no getfsstat row
    // has that path, so the row is found by the device the entry reports,
    // with its cached sizes, and nothing is asked of the mount itself.
    let data = Path::new("/System/Volumes/Data");
    if !data.exists() {
        duscope_testkit::skip("this system has no Data volume at /System/Volumes/Data");
        return;
    }
    let dev = crate::Provider::root(&MacProvider::new(), data, &WalkOptions::default())
        .unwrap()
        .dev;
    let spelled = Path::new("/System/../System/Volumes/Data");
    let info = super::volume::mount_info(spelled, dev).unwrap();
    assert_eq!(info.mount_point, data);
    assert!(info.total_bytes > 0, "the getfsstat row's cached sizes");
}

#[test]
fn p1_walk_05_no_creation_time_is_none_through_lstat_too() {
    // devfs keeps no creation time: the bulk read leaves ATTR_CMN_CRTIME
    // out, and lstat reports 0.
    let opts = WalkOptions {
        attrs: crate::Attrs::Full,
        ..WalkOptions::default()
    };
    let null = Path::new("/dev/null");
    let st = lstat(null);
    if st.st_birthtime != 0 {
        return;
    }
    let entry = super::stat::from_stat(crate::NameRef::from("null"), &st, opts.attrs);
    assert_eq!(entry.full.unwrap().btime_ns, None);
    let root = crate::Provider::root(&MacProvider::new(), null, &opts).unwrap();
    assert_eq!(root.full.unwrap().btime_ns, None, "the native read agrees");
}

#[test]
fn p1_walk_07_a_modified_clone_may_share_but_names_no_group() {
    // Built in a private directory, not the shared fixture tree: the case
    // needs a clone written to in place, and a case added to the fixture
    // manifest would change the totals of every golden file.
    let env = TestEnv::new();
    let dir = env.tmp_dir().join("clones");
    std::fs::create_dir_all(&dir).unwrap();
    let original = dir.join("original.bin");
    std::fs::write(&original, vec![7u8; 1 << 20]).unwrap();
    let cp = |name: &str| {
        let out = env
            .command("cp")
            .arg("-c")
            .arg(&original)
            .arg(dir.join(name))
            .output()
            .unwrap();
        out.status.success()
    };
    if !cp("pure.bin") || !cp("partial.bin") {
        duscope_testkit::skip("cp -c cannot clone here: not APFS");
        return;
    }
    // Overwrite the first 64 KiB of one clone in place.
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join("partial.bin"))
            .unwrap();
        file.write_all(&vec![9u8; 64 * 1024]).unwrap();
        file.sync_all().unwrap();
    }
    let (entries, _) = walk_paths(&MacProvider::new(), &dir, &WalkOptions::default());
    let share = |name: &str| entries[&dir.join(name)].share;
    let Share::Clone(id) = share("original.bin") else {
        panic!("{:?}", share("original.bin"));
    };
    assert_eq!(share("pure.bin"), Share::Clone(id));
    assert_eq!(share("partial.bin"), Share::MayShare);
    assert!(
        entries[&dir.join("partial.bin")]
            .flags
            .contains(Flags::MAY_SHARE)
    );
}

#[test]
fn p1_walk_06_the_system_and_data_volumes_have_their_own_mount_ids() {
    // macOS 26 gives the two volumes of the boot volume group one st_dev;
    // their real devices differ.
    let slash = read_one("/", 0);
    let (Some(users), Some(system)) = (
        slash.iter().find(|e| e.name.as_bytes() == b"Users"),
        slash.iter().find(|e| e.name.as_bytes() == b"System"),
    ) else {
        duscope_testkit::skip("/ has no Users or no System here");
        return;
    };
    if users.boundary != Boundary::Firmlink {
        duscope_testkit::skip("/Users is not a firmlink here");
        return;
    }
    assert_ne!(
        users.mnt_id, system.mnt_id,
        "the Data volume is another mount"
    );
    let root = crate::Provider::root(&MacProvider::new(), Path::new("/"), &WalkOptions::default())
        .unwrap();
    assert_eq!(root.mnt_id, system.mnt_id);
    // The root's volume row carries the root entry's own device, as every
    // other row carries its entry's, so no two rows share a device: a
    // System-volume root is not reported with the Data volume's.
    let opts = WalkOptions {
        one_file_system: true,
        ..WalkOptions::default()
    };
    let (mut root_dev, mut volumes) = (None, Vec::new());
    walk_with(
        &MacProvider::new(),
        Path::new("/System/Volumes"),
        &opts,
        |event| match event {
            ScanEvent::Entry(entry) if entry.dir == Some(crate::DirId::ROOT) => {
                root_dev = Some(entry.dev);
            }
            ScanEvent::Volume(volume) => volumes.push(volume),
            _ => {}
        },
    )
    .unwrap();
    assert_eq!(Some(volumes[0].dev), root_dev, "the root's volume row");
    let devs: std::collections::HashSet<u64> = volumes.iter().map(|v| v.dev).collect();
    assert_eq!(devs.len(), volumes.len(), "{volumes:?}");
}

#[test]
fn p1_walk_04_the_fallback_provider_turns_dataless_downloads_off() {
    assert!(crate::platform::fallback().is_some());
    assert_eq!(
        ffi::dataless_policy().unwrap(),
        ffi::IOPOL_MATERIALIZE_DATALESS_FILES_OFF
    );
}

#[test]
fn p1_bench_02_the_default_follows_the_result_file() {
    // bench/results/clone-attributes-macos.json decides the --clones
    // default and drops PRIVATESIZE; the scanner must agree with it.
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../bench/results/clone-attributes-macos.json");
    let text = std::fs::read_to_string(&file).unwrap();
    let decided_on = text.contains("\"clones_default\": \"on\"");
    assert!(decided_on || text.contains("\"clones_default\": \"off\""));
    assert_eq!(WalkOptions::default().clones, decided_on);
    for attrs in [crate::Attrs::Basic, crate::Attrs::Full] {
        let opts = WalkOptions {
            attrs,
            clones: true,
            ..WalkOptions::default()
        };
        let request = Request::bulk(&opts);
        assert_eq!(
            request.attrs.forkattr & libc::ATTR_CMNEXT_PRIVATESIZE,
            0,
            "PRIVATESIZE is not asked for"
        );
        assert_ne!(request.attrs.forkattr & libc::ATTR_CMNEXT_CLONEID, 0);
    }
}

#[test]
fn p5_core_11_the_vnode_record_has_the_kernels_layout() {
    // sizeof(struct vnode_fdinfowithpath) in <sys/proc_info.h>: a shorter
    // record would make proc_pidfdinfo refuse every descriptor.
    assert_eq!(size_of::<ffi::VnodeFdInfoWithPath>(), 1200);
}

#[test]
fn p5_core_11_open_for_write_lists_this_users_files_below_the_root_alone() {
    let env = TestEnv::new();
    let tmp = std::fs::canonicalize(env.tmp_dir()).unwrap();
    let (under, beside) = (tmp.join("under"), tmp.join("beside"));
    for dir in [&under, &beside] {
        std::fs::create_dir_all(dir.join("d")).unwrap();
    }
    // Held open for writing below the root and beside it, open for reading
    // only, and written and closed.
    let written = under.join("d/written.log");
    let held = std::fs::File::create(&written).unwrap();
    let outside = std::fs::File::create(beside.join("d/outside.log")).unwrap();
    std::fs::write(under.join("read.txt"), b"x").unwrap();
    let read = std::fs::File::open(under.join("read.txt")).unwrap();
    std::fs::write(under.join("closed.txt"), b"x").unwrap();
    let provider = MacProvider::default();
    // A file this process wrote, closed since or open for reading only, can
    // still be open for writing in a child that another test of this binary
    // started while it was: the child holds a copy of each of the process's
    // descriptors until its program starts, and it is a process of this
    // user. So each list is asked for until it is what the test holds open
    // for writing, within CHILDREN_START_WITHIN.
    let lists = |root: &Path, want: &[PathBuf]| {
        let asked = Instant::now();
        loop {
            let open = provider.open_for_write(root);
            if open == want {
                break;
            }
            assert!(
                asked.elapsed() < CHILDREN_START_WITHIN,
                "{}: {open:?}, not {want:?}, {CHILDREN_START_WITHIN:?} on",
                root.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    lists(&under, std::slice::from_ref(&written));
    lists(&tmp, &[beside.join("d/outside.log"), written.clone()]);
    // Below the Data volume's mount point, the same file as a walk that
    // enters the volume there reaches it, beside the firmlinked spelling.
    if let Some(data) = super::firmlinks().iter().find_map(|link| {
        Some(
            Path::new(super::DATA_MOUNT)
                .join(&link.target)
                .join(written.strip_prefix(&link.source).ok()?),
        )
    }) {
        assert!(provider.open_for_write(Path::new("/")).contains(&written));
        assert!(provider.open_for_write(Path::new("/")).contains(&data));
        assert!(
            provider
                .open_for_write(Path::new(super::DATA_MOUNT))
                .contains(&data)
        );
    }
    // Another user's processes hold none of this process's files.
    let other = crate::effective_uid().wrapping_add(1);
    assert!(super::open_files::open_for_write(&under, other).is_empty());
    drop((held, outside, read));
    lists(&tmp, &[]);
}

/// How long a test waits for the children other tests started to start
/// their programs, and so to close the copies of its descriptors they hold:
/// a child takes milliseconds to start unless the machine is loaded.
const CHILDREN_START_WITHIN: Duration = Duration::from_secs(30);

/// The directory `name`, made in the directory open on `dir` and opened:
/// past 1,023 bytes no path leads to it, so it is reached by descriptor.
fn mkdir_at(dir: &OwnedFd, name: &CStr) -> OwnedFd {
    // SAFETY: `dir` is open and `name` is NUL-terminated.
    let made = unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) };
    assert_eq!(made, 0, "{}", std::io::Error::last_os_error());
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: as above; without O_CREAT no mode is read.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    // SAFETY: `fd` was just opened and nothing else owns it.
    unsafe { OwnedFd::from_raw_fd(fd) }
}

/// The file `name`, created in the directory open on `dir` and held open
/// for writing alone (`O_WRONLY | O_CREAT`).
fn hold_at(dir: &OwnedFd, name: &CStr) -> OwnedFd {
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_CLOEXEC;
    // SAFETY: `dir` is open and `name` is NUL-terminated; the mode is the
    // variadic argument O_CREAT reads.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o644) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    // SAFETY: `fd` was just opened and nothing else owns it.
    unsafe { OwnedFd::from_raw_fd(fd) }
}

#[test]
fn p5_walk_12_a_file_held_open_at_a_path_past_1023_bytes_is_listed_whole() {
    // libproc's record of an open file holds at most 1,023 bytes of its
    // path, and past that only its last names, a path below no root. The
    // file is named by its volume and inode instead (`fsgetpath`), whole
    // up to 4,095 bytes.
    let env = TestEnv::new();
    let root = std::fs::canonicalize(env.tmp_dir()).unwrap().join("long");
    std::fs::create_dir(&root).unwrap();
    let (mut dir, mut path) = (posix::open_dir(&root).unwrap(), root.clone());
    // The control, beside the long paths.
    let mut held = vec![(hold_at(&dir, c"short.log"), root.join("short.log"))];
    let name = "x".repeat(200);
    let c_name = CString::new(name.as_str()).unwrap();
    while path.as_os_str().len() + 1 + name.len() <= 3_850 {
        dir = mkdir_at(&dir, &c_name);
        path.push(&name);
        if held.len() == 1 && path.as_os_str().len() > 1_100 {
            held.push((hold_at(&dir, c"mid.log"), path.join("mid.log")));
        }
    }
    // Down to 3,860 bytes, and there the longest path fsgetpath spells,
    // and one byte more.
    let filler = "y".repeat(3_860 - path.as_os_str().len() - 1);
    dir = mkdir_at(&dir, &CString::new(filler.as_str()).unwrap());
    path.push(&filler);
    for length in [4_095, 4_096] {
        let name = "z".repeat(length - path.as_os_str().len() - 1);
        let file = path.join(&name);
        assert_eq!(file.as_os_str().len(), length);
        held.push((hold_at(&dir, &CString::new(name).unwrap()), file));
    }
    // What the kernel's record says of the file at 1,1xx bytes: its last
    // names alone.
    let (mid, at_4095) = (&held[1], &held[2]);
    assert!(
        (1_024..1_400).contains(&mid.1.as_os_str().len()),
        "{}",
        mid.1.display()
    );
    let pid = i32::try_from(std::process::id()).unwrap();
    let record = ffi::vnode_fd(pid, mid.0.as_raw_fd()).unwrap();
    assert!(record.path.len() < 1_024, "{}", record.path.len());
    assert!(mid.1.as_os_str().as_bytes().ends_with(&record.path));
    let listed = MacProvider::default().open_for_write(&root);
    let expected = [held[0].1.clone(), mid.1.clone(), at_4095.1.clone()];
    // The lengths first, which a failure prints legibly.
    let lengths = |paths: &[PathBuf]| -> Vec<usize> {
        paths.iter().map(|path| path.as_os_str().len()).collect()
    };
    assert_eq!(lengths(&listed), lengths(&expected));
    assert_eq!(listed, expected);
}

#[test]
fn p5_walk_12_a_record_of_258_bytes_below_a_765_byte_name_is_a_tail() {
    // The longest name APFS takes, 255 UTF-16 units of 3 UTF-8 bytes each,
    // does not fit in the record above a tail of 258 bytes: the record is
    // that tail, the shortest one there is, and not a whole path.
    let env = TestEnv::new();
    let root = std::fs::canonicalize(env.tmp_dir()).unwrap().join("wide");
    std::fs::create_dir(&root).unwrap();
    let wide = "\u{4e2d}".repeat(255);
    assert_eq!(wide.len(), 765);
    let (a, b) = ("a".repeat(128), "b".repeat(128));
    let dir = mkdir_at(
        &posix::open_dir(&root).unwrap(),
        &CString::new(wide.as_str()).unwrap(),
    );
    let dir = mkdir_at(&dir, &CString::new(a.as_str()).unwrap());
    let held = hold_at(&dir, &CString::new(b.as_str()).unwrap());
    let pid = i32::try_from(std::process::id()).unwrap();
    let record = ffi::vnode_fd(pid, held.as_raw_fd()).unwrap();
    assert_eq!(record.path, format!("/{a}/{b}").into_bytes());
    assert_eq!(record.path.len(), 258);
    assert_eq!(
        MacProvider::default().open_for_write(&root),
        [root.join(&wide).join(&a).join(&b)]
    );
}

#[test]
fn p5_walk_12_root_lists_every_process_and_a_user_their_own() {
    // proc_listpids' type and its argument (<sys/proc_info.h>):
    // PROC_ALL_PIDS for root, who may read every process's descriptors, and
    // PROC_UID_ONLY with the user for anyone else.
    assert_eq!(ffi::pid_filter(0), (1, 0));
    for uid in [1, 501, u32::MAX - 1] {
        assert_eq!(ffi::pid_filter(uid), (4, uid));
    }
    // Asked for root's view, a process lists every process it may read,
    // its own among them, which holds the file: a list of root's processes
    // alone holds it only when this process is root's.
    let env = TestEnv::new();
    let under = std::fs::canonicalize(env.tmp_dir()).unwrap().join("under");
    std::fs::create_dir(&under).unwrap();
    let written = under.join("held.log");
    let held = std::fs::File::create(&written).unwrap();
    assert_eq!(
        super::open_files::open_for_write(&under, 0),
        std::slice::from_ref(&written)
    );
    drop(held);
}

/// Run as root, the list holds the files every process holds open for
/// writing, another user's too. Only root starts a process as another
/// user, so it runs under root with `DUSCOPE_TEST_PLATFORM=1` (CI's
/// platform job), and is skipped otherwise.
#[test]
#[ignore = "starts a process as another user; root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_12_macos_run_as_root_another_users_writer_is_listed() {
    use std::io::BufRead as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;

    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1")
        || crate::effective_uid() != 0
    {
        eprintln!("skipped: needs root and DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    // `nobody`: -2, as user and as group, on macOS.
    let nobody = u32::MAX - 1;
    let env = TestEnv::new();
    let under = std::fs::canonicalize(env.tmp_dir()).unwrap().join("under");
    std::fs::create_dir(&under).unwrap();
    let written = under.join("held.log");
    // The file is the other user's process's standard error, and this
    // process's copy is closed once it has started: only the other user's
    // process holds it.
    let mut child = env
        .command("/bin/sh")
        .args(["-c", "echo started; read -r line; exit 0"])
        .current_dir("/")
        .uid(nobody)
        .gid(nobody)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&written).unwrap())
        .spawn()
        .unwrap();
    let mut started = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut started)
        .unwrap();
    let listed = MacProvider::default().open_for_write(&under);
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert_eq!(started, "started\n");
    assert_eq!(listed, [written]);
}

#[test]
fn p5_walk_07_the_file_list_leaves_dataallocsize_out() {
    // Requested and parsed since P1-WALK-03 and read by nothing (DEV-217);
    // `allocated` is ATTR_FILE_ALLOCSIZE's.
    let basic = libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;
    for (attrs, clones) in [
        (crate::Attrs::Basic, false),
        (crate::Attrs::Basic, true),
        (crate::Attrs::Full, false),
    ] {
        let opts = WalkOptions {
            attrs,
            clones,
            ..WalkOptions::default()
        };
        let request = Request::bulk(&opts);
        assert_eq!(request.attrs.fileattr, basic, "{attrs:?}, clones {clones}");
        assert_eq!(request.attrs.fileattr & libc::ATTR_FILE_DATAALLOCSIZE, 0);
    }
}

/// The macOS provider, noting the `QoS` class of each thread a directory is
/// read on.
struct Classes {
    inner: MacProvider,
    seen: std::sync::Mutex<Vec<u32>>,
}

impl Provider for Classes {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<crate::ScanError>,
    ) -> std::io::Result<()> {
        self.seen.lock().unwrap().push(ffi::qos_class().unwrap());
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn worker_started(&self) {
        self.inner.worker_started();
    }

    fn volume(&self, path: &Path) -> std::io::Result<crate::VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> std::io::Result<Entry> {
        self.inner.root(path, opts)
    }
}

/// The `QoS` classes the walk's workers read a tree of twenty directories
/// at, through `inner`.
fn worker_classes(env: &TestEnv, inner: MacProvider) -> Vec<u32> {
    let root = env.tmp_dir().join("qos");
    for i in 0..20 {
        std::fs::create_dir_all(root.join(format!("d{i}"))).unwrap();
        std::fs::write(root.join(format!("d{i}/f")), b"x").unwrap();
    }
    let provider = Classes {
        inner,
        seen: std::sync::Mutex::new(Vec::new()),
    };
    let opts = WalkOptions {
        threads: 4,
        ..WalkOptions::default()
    };
    walk_with(&provider, &root, &opts, |_| {}).unwrap();
    provider.seen.into_inner().unwrap()
}

#[test]
fn p5_walk_07_workers_read_at_the_user_initiated_class() {
    let env = TestEnv::new();
    let user_initiated = libc::qos_class_t::QOS_CLASS_USER_INITIATED as u32;
    let classes = worker_classes(&env, MacProvider::default());
    assert_eq!(classes.len(), 21, "the root and its twenty directories");
    assert!(
        classes.iter().all(|&class| class == user_initiated),
        "{classes:x?}"
    );
    // With the knob a worker keeps the class a thread starts with.
    let default = std::thread::spawn(|| ffi::qos_class().unwrap())
        .join()
        .unwrap();
    assert_ne!(default, user_initiated);
    let kept = MacProvider {
        keep_qos: true,
        ..MacProvider::default()
    };
    let classes = worker_classes(&TestEnv::new(), kept);
    assert!(
        classes.iter().all(|&class| class == default),
        "{classes:x?}"
    );
}

#[test]
fn p5_walk_07_the_knob_keeps_the_class_in_a_debug_build_alone() {
    let value = |v: &str| Some(std::ffi::OsString::from(v));
    assert_eq!(
        super::keeps_qos(value("default").as_deref()),
        cfg!(debug_assertions)
    );
    assert!(!super::keeps_qos(value("user_initiated").as_deref()));
    assert!(!super::keeps_qos(None));
}

#[test]
fn p5_sec_12_a_record_whose_name_is_not_one_component_is_never_an_entry() {
    // Hand-packed records through the real decoder and the real filing of
    // what it decodes (`take`): names that are not one path component, as a
    // filesystem's driver or a record decoded wrongly could give, each as a
    // complete directory, a mount point read again by name, a file and an
    // error. None becomes an entry and none is read by name: each is warned
    // of and counted as an entry that could not be read, with no name.
    let env = TestEnv::new();
    let root = env.tmp_dir().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    let fd = posix::open_dir(&root).unwrap();
    let dir = DirHandle::detached(&root, 0);
    let opts = WalkOptions::default();
    let request = Request::bulk(&opts);
    let names: [&'static [u8]; 6] = [b"..", b".", b"a/b", b"/etc", b"", b"a\0b"];
    let mut single = ffi::AttrBuf::new(stat::BUFFER_BYTES);
    let (mut out, mut errs) = (Vec::new(), Vec::new());
    let before = posix::calls::now();
    for name in names {
        for record in [
            Packed::dir(name, 0),
            Packed::dir(name, libc::DIR_MNTSTATUS_MNTPOINT),
            Packed::file(name, 1, 512),
            Packed::file(name, 0, 0).error(libc::EACCES),
        ] {
            let record = record.bytes(&request);
            let decoded =
                bulk::parse(&record, &request).map_or(Decoded::Nameless, |r| r.decode(&request));
            super::take(
                &dir,
                fd.as_fd(),
                &opts,
                &mut single,
                decoded,
                &mut out,
                &mut errs,
            );
        }
    }
    assert_eq!(posix::calls::now(), before, "a name was read");
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(errs.len(), names.len() * 4);
    for error in &errs {
        assert_eq!((error.name.as_bytes(), error.errno), (&b""[..], crate::EIO));
    }
    // The empty name is a record with no name, counted the same.
    for name in names.iter().filter(|name| !name.is_empty()) {
        assert!(
            crate::names::tests::was_refused(name),
            "{} was not warned of",
            name.escape_ascii()
        );
    }
}

/// What a walk met: every entry by its path, each directory it listed
/// without entering and why, and the volumes it reported.
struct Walked {
    entries: BTreeMap<PathBuf, Entry>,
    skipped: BTreeMap<PathBuf, crate::Skip>,
    volumes: Vec<crate::VolumeInfo>,
    summary: crate::WalkSummary,
}

impl Walked {
    /// Whether the walk read anything below `dir`.
    fn read_below(&self, dir: &Path) -> bool {
        self.entries
            .keys()
            .any(|path| path.starts_with(dir) && path != dir)
    }
}

fn walk_all(provider: &MacProvider, root: &Path, opts: &WalkOptions) -> Walked {
    let mut dirs: BTreeMap<crate::DirId, PathBuf> = BTreeMap::new();
    let (mut entries, mut skipped, mut volumes) = (BTreeMap::new(), BTreeMap::new(), Vec::new());
    let summary = walk_with(provider, root, opts, |event| match event {
        ScanEvent::Entry(entry) => {
            let path = if entry.dir == Some(crate::DirId::ROOT) {
                root.to_owned()
            } else {
                dirs[&entry.parent].join(entry.name.as_os_str())
            };
            if let Some(id) = entry.dir {
                dirs.insert(id, path.clone());
            }
            entries.insert(path, entry);
        }
        ScanEvent::Skipped { dir, reason, .. } => {
            skipped.insert(dirs[&dir].clone(), reason);
        }
        ScanEvent::Volume(volume) => volumes.push(volume),
        _ => {}
    })
    .unwrap();
    Walked {
        entries,
        skipped,
        volumes,
        summary,
    }
}

/// [`FIRMLINK_TABLE`]'s firmlinks.
fn firmlink_table() -> Vec<super::Firmlink> {
    FIRMLINK_TABLE
        .into_iter()
        .filter_map(super::Firmlink::parse)
        .collect()
}

#[test]
fn p5_walk_17_a_root_that_holds_every_firmlink_lists_what_they_lead_to() {
    let table = firmlink_table();
    let mount = Path::new(super::DATA_MOUNT);
    let out = |way, root: &str, one_file_system| {
        super::left_out(way, mount, &table, Path::new(root), one_file_system)
    };
    for one_file_system in [false, true] {
        // A scan of / reads each firmlinked directory through its
        // firmlink, so below the mount point it is listed, not entered.
        assert!(out(super::Way::Target, "/", one_file_system));
        assert!(!out(super::Way::Firmlink, "/", one_file_system));
        // Every other root reads it below the mount point, where it meets it.
        for root in [
            "/System",
            "/System/Volumes",
            "/System/Volumes/Data",
            "/Users",
        ] {
            assert!(!out(super::Way::Target, root, one_file_system), "{root}");
        }
    }
    // A scan of /System enters the mount point, and leaves out the
    // firmlinks below it; under -x it keeps the firmlinks.
    assert!(out(super::Way::Firmlink, "/System", false));
    assert!(!out(super::Way::Firmlink, "/System", true));
    // -x keeps a scan of / on the Data volume too, and no other root.
    let layout = super::Layout {
        dev: Some(7),
        links: table.clone(),
        ..super::Layout::default()
    };
    assert_eq!(layout.joined(Path::new("/")), Some(7));
    for root in [
        "/System",
        "/System/Volumes",
        "/Users",
        "/System/Volumes/Data",
    ] {
        assert_eq!(layout.joined(Path::new(root)), None, "{root}");
    }
    // No firmlinks, no volume group to keep to.
    let none = super::Layout {
        dev: Some(7),
        ..super::Layout::default()
    };
    assert_eq!(none.joined(Path::new("/")), None);
}

#[test]
fn p5_walk_17_a_folder_below_slash_differs_where_slash_lists_a_firmlinked_directory() {
    for one_file_system in [false, true] {
        // A scan of the mount point, or of a folder holding it, reads the
        // firmlinked directories below it, which a scan of / lists.
        for folder in [
            "/System",
            "/System/Volumes",
            "/System/Volumes/Data",
            "/System/Volumes/Data/Users",
            "/System/Volumes/Data/System/Library",
        ] {
            assert!(
                differs("/", folder, one_file_system, false),
                "{folder} -x {one_file_system}"
            );
        }
        // Nothing the rule decides lies below these, or both roots decide it
        // alike.
        for folder in ["/System/Volumes/Data/sw", "/Users", "/System/Library"] {
            assert!(
                !differs("/", folder, one_file_system, false),
                "{folder} -x {one_file_system}"
            );
        }
    }
    // -x enters the mount point in a scan of /, and in no scan of a folder
    // below /: in a scan of /System it stays out, as it does in a scan of
    // /System/Volumes.
    assert!(!differs("/System", "/System/Volumes", true, false));
}

#[test]
fn p5_walk_17_a_walk_lists_the_directories_firmlinks_lead_to_and_reads_the_rest() {
    let env = TestEnv::new();
    let root = std::fs::canonicalize(env.tmp_dir()).unwrap().join("group");
    let mount = root.join("sv/data");
    // The firmlinks' own paths, plain directories here, and on the "Data
    // volume" the directories they lead to, a folder they do not lead to,
    // and a folder above firmlinked ones.
    for (path, bytes) in [
        ("Users/u/a.bin", 4096),
        ("System/Library/Caches/x.bin", 4096),
        ("sv/data/Users/u/a.bin", 4096),
        ("sv/data/sw/b.bin", 65536),
        ("sv/data/System/Library/Caches/c.bin", 4096),
        ("sv/data/System/Library/Other/d.bin", 4096),
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![1u8; bytes]).unwrap();
    }
    let opts = WalkOptions::default();
    let dev = Provider::root(&MacProvider::new(), &root, &opts)
        .unwrap()
        .dev;
    let links = vec![
        super::Firmlink {
            source: root.join("Users"),
            target: PathBuf::from("Users"),
        },
        super::Firmlink {
            source: root.join("System/Library/Caches"),
            target: PathBuf::from("System/Library/Caches"),
        },
    ];
    let provider = MacProvider {
        layout: Some(super::Layout::read(mount.clone(), Some(dev), links)),
        ..MacProvider::default()
    };
    let layout = provider.layout.as_ref().unwrap();
    assert_eq!(layout.targets.len(), 2, "{layout:?}");
    let firmlinked = [mount.join("Users"), mount.join("System/Library/Caches")];
    for one_file_system in [false, true] {
        let opts = WalkOptions {
            one_file_system,
            ..WalkOptions::default()
        };
        // The root holds every firmlink: each firmlinked directory is read
        // through its firmlink and listed, not entered, below the mount
        // point; the rest of the "volume" is read.
        let walked = walk_all(&provider, &root, &opts);
        for dir in &firmlinked {
            assert_eq!(
                walked.skipped.get(dir),
                Some(&crate::Skip::Firmlinked),
                "-x {one_file_system}"
            );
            assert!(!walked.read_below(dir), "{}", dir.display());
        }
        assert_eq!(walked.skipped.len(), 2, "{:?}", walked.skipped);
        for file in [
            "Users/u/a.bin",
            "System/Library/Caches/x.bin",
            "sv/data/sw/b.bin",
            "sv/data/System/Library/Other/d.bin",
        ] {
            assert!(walked.entries.contains_key(&root.join(file)), "{file}");
        }
        // The roots that do not hold every firmlink read those directories
        // where they meet them.
        for below in [root.join("sv"), mount.clone()] {
            let walked = walk_all(&provider, &below, &opts);
            assert!(walked.skipped.is_empty(), "{:?}", walked.skipped);
            assert!(walked.entries.contains_key(&mount.join("Users/u/a.bin")));
        }
    }
}

#[test]
fn p5_walk_17_this_systems_firmlinks_lead_to_directories_below_the_mount_point() {
    if super::data_volume().is_none() || !Path::new(super::DATA_MOUNT).exists() {
        duscope_testkit::skip("this system has no Data volume at /System/Volumes/Data");
        return;
    }
    // Reads the firmlink table, stats its paths and lists /,
    // /System/Volumes and the Data volume's top directory; walks nothing.
    let layout = super::Layout::system();
    assert_eq!(layout.dev, super::data_volume());
    assert_eq!(layout.targets.len(), layout.links.len(), "{layout:?}");
    let users_link = read_one("/", 0)
        .into_iter()
        .find(|e| e.name.as_bytes() == b"Users")
        .unwrap();
    let top = read_one(super::DATA_MOUNT, 3);
    let users = top.iter().find(|e| e.name.as_bytes() == b"Users").unwrap();
    // The firmlink and the directory it leads to are one directory.
    assert_eq!(users.boundary, Boundary::None);
    assert_eq!((users.dev, users.ino), (users_link.dev, users_link.ino));
    assert!(layout.targets.contains(&users.ino));
    let provider = MacProvider::new();
    let opts = WalkOptions::default();
    // The Data volume's top directory, read as it is in a scan rooted
    // `root_depth` levels up.
    let skip = |entry: &Entry, root_depth: u32| {
        let mut dir = crate::DirHandle::detached(super::DATA_MOUNT, root_depth);
        dir.mnt_id = entry.mnt_id;
        Provider::skip(&provider, &dir, entry, &opts)
    };
    assert_eq!(skip(users, 3), Some(crate::Skip::Firmlinked), "rooted at /");
    assert_eq!(skip(users, 2), None, "rooted at /System");
    assert_eq!(skip(users, 0), None, "rooted at the mount point");
    // A directory no firmlink leads to is read in a scan of /: Data's usr
    // holds firmlinked directories, and is not one.
    if let Some(usr) = top.iter().find(|e| e.name.as_bytes() == b"usr") {
        assert_eq!(skip(usr, 3), None);
    }
    // The mount point itself is entered from every root.
    let data = read_one("/System/Volumes", 2)
        .into_iter()
        .find(|e| e.name.as_bytes() == b"Data")
        .unwrap();
    assert_eq!(data.boundary, Boundary::Mount);
    for root_depth in [0, 1, 2] {
        let dir = crate::DirHandle::detached("/System/Volumes", root_depth);
        assert_eq!(Provider::skip(&provider, &dir, &data, &opts), None);
    }
    // And -x enters it in a scan of /, spelled any way, alone.
    assert_eq!(super::joined_volume(Path::new("/")), Some(data.mnt_id));
    assert_eq!(
        super::joined_volume(Path::new("/System/..")),
        Some(data.mnt_id)
    );
    assert_eq!(super::joined_volume(Path::new("/System")), None);
    assert_eq!(provider.joined_volume(Path::new("/")), Some(data.mnt_id));
}

/// The walk of a tree holding a mounted volume, which a layout makes the
/// "Data volume" of a volume group rooted at the tree: `-x` enters it from
/// that root alone, and every walk counts each file once. It attaches a disk
/// image, so it runs only with `DUSCOPE_TEST_PLATFORM=1`
/// (`just platform-tests`).
#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_17_macos_x_enters_the_data_volume_from_the_groups_root_alone() {
    let env = TestEnv::new();
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let work = std::fs::canonicalize(env.tmp_dir()).unwrap().join("image");
    let root = work.join("group");
    let mount = root.join("sv/data");
    std::fs::create_dir_all(&mount).unwrap();
    let image = work.join("data.dmg");
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"32m",
        &"-fs",
        &"APFS",
        &"-volname",
        &"DUSCOPE",
        &image,
    ]);
    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
    let _detach = Detach(&env, mount.clone());
    let opts = WalkOptions::default();
    let root_entry = Provider::root(&MacProvider::new(), &root, &opts).unwrap();
    let data = Provider::root(&MacProvider::new(), &mount, &opts).unwrap();
    assert_ne!(data.dev, root_entry.dev, "the image is a volume of its own");
    for (path, bytes) in [
        ("Users/u/a.bin", 4096),
        ("sv/data/Users/u/a.bin", 4096),
        ("sv/data/sw/b.bin", 65536),
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![1u8; bytes]).unwrap();
    }
    let links = vec![super::Firmlink {
        source: root.join("Users"),
        target: PathBuf::from("Users"),
    }];
    let provider = MacProvider {
        layout: Some(super::Layout::read(mount.clone(), Some(data.dev), links)),
        ..MacProvider::default()
    };
    let x = WalkOptions {
        one_file_system: true,
        ..WalkOptions::default()
    };
    for opts in [&opts, &x] {
        let label = format!("-x {}", opts.one_file_system);
        let walked = walk_all(&provider, &root, opts);
        // The mount point is entered, the Data volume reported once, entered.
        assert!(!walked.skipped.contains_key(&mount), "{label}");
        let reported: Vec<bool> = walked
            .volumes
            .iter()
            .filter(|v| v.mnt_id == data.mnt_id)
            .map(crate::VolumeInfo::entered)
            .collect();
        assert_eq!(reported, [true], "{label}");
        assert_eq!(walked.summary.mounts_excluded, 0, "{label}");
        // What the firmlink leads to is read through it, once.
        assert_eq!(
            walked.skipped.get(&mount.join("Users")),
            Some(&crate::Skip::Firmlinked),
            "{label}"
        );
        assert!(!walked.read_below(&mount.join("Users")), "{label}");
        for file in ["Users/u/a.bin", "sv/data/sw/b.bin"] {
            assert!(
                walked.entries.contains_key(&root.join(file)),
                "{label} {file}"
            );
        }
    }
    // Below the group's root, -x keeps the mount point out, as it does any
    // other volume's; without -x the walk enters it and reads all of it.
    let below = root.join("sv");
    let walked = walk_all(&provider, &below, &x);
    assert_eq!(
        walked.skipped.get(&mount),
        Some(&crate::Skip::OneFileSystem)
    );
    assert!(!walked.read_below(&mount));
    let walked = walk_all(&provider, &below, &opts);
    assert!(walked.skipped.is_empty(), "{:?}", walked.skipped);
    assert!(walked.entries.contains_key(&mount.join("Users/u/a.bin")));
    // This system's layout is not the tree's: -x keeps the mount point out.
    let walked = walk_all(&MacProvider::new(), &root, &x);
    assert_eq!(
        walked.skipped.get(&mount),
        Some(&crate::Skip::OneFileSystem)
    );
    env.hdiutil(&[&"detach", &mount]);
}

/// Detaches the image mounted at its path, if it is still attached, when
/// dropped.
struct Detach<'a>(&'a TestEnv, PathBuf);

impl Drop for Detach<'_> {
    fn drop(&mut self) {
        let _ = self
            .0
            .command("hdiutil")
            .args(["detach", "-force"])
            .arg(&self.1)
            .output();
    }
}

/// Makes and attaches an HFS+ image of 64 MB under `work`, at `mount`,
/// which the returned guard detaches.
fn hfs_image<'a>(env: &'a TestEnv, work: &Path, mount: &Path) -> Detach<'a> {
    std::fs::create_dir_all(mount).unwrap();
    let image = work.join("hfs.dmg");
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"64m",
        &"-fs",
        &"Journaled HFS+",
        &"-volname",
        &"DUSCOPE",
        &image,
    ]);
    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
    Detach(env, mount.to_owned())
}

/// `du -sk path`, in bytes.
fn du_bytes(env: &TestEnv, path: &Path) -> u64 {
    let out = env
        .command("/usr/bin/du")
        .arg("-sk")
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "du: {out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    text.split_whitespace()
        .next()
        .unwrap()
        .parse::<u64>()
        .unwrap()
        * 1024
}

/// P5-WALK-19: a walk looks up afresh whether its volumes' folders hold
/// blocks: what the thread that starts it learnt in a walk before may name
/// another volume now, as when an image is detached and another attached
/// under the same device number. So does a walk whose root is held, as
/// `scan` holds its root and `clean` the item it measures.
#[test]
fn p5_walk_19_macos_a_walk_looks_up_its_volumes_afresh() {
    use std::os::unix::fs::MetadataExt as _;
    let env = TestEnv::new();
    let dir = std::fs::canonicalize(env.tmp_dir()).unwrap();
    let dev = std::fs::metadata(&dir).unwrap().dev();
    let holds = bulk::folders_hold_blocks(dev);
    // As if a walk before had met an HFS+ volume (or another) under it.
    bulk::assume_folder_blocks(dev, !holds);
    assert_eq!(bulk::folders_hold_blocks(dev), !holds);
    MacProvider::new()
        .root(&dir, &WalkOptions::default())
        .unwrap();
    assert_eq!(bulk::folders_hold_blocks(dev), holds, "a root read by path");
    bulk::assume_folder_blocks(dev, !holds);
    let parent = crate::CheckedDir::open(dir.parent().unwrap()).unwrap();
    let opts = WalkOptions {
        held_root: Some(std::sync::Arc::new(
            parent.hold(dir.file_name().unwrap()).unwrap(),
        )),
        ..WalkOptions::default()
    };
    crate::walk_with(&MacProvider::new(), &dir, &opts, |_| {}).unwrap();
    assert_eq!(bulk::folders_hold_blocks(dev), holds, "a held root");
}

/// P5-WALK-19: an HFS+ folder holds no blocks of its own, as `stat` and
/// `du` say, where `getattrlist` makes up a block for it, so the walk's
/// total is `du`'s. It attaches a disk image, so it runs only with
/// `DUSCOPE_TEST_PLATFORM=1`; it needs no root.
#[test]
#[ignore = "attaches an HFS+ image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_19_macos_an_hfs_folder_holds_no_blocks_as_du_counts() {
    let env = TestEnv::new();
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let work = std::fs::canonicalize(env.tmp_dir()).unwrap().join("hfs");
    let mount = work.join("mnt");
    let detach = hfs_image(&env, &work, &mount);
    let root = mount.join("t");
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::create_dir_all(root.join("many")).unwrap();
    std::fs::write(root.join("a/f"), vec![1u8; 10 * 1024]).unwrap();
    for i in 0..300 {
        std::fs::write(root.join(format!("many/a-longish-name-{i}")), b"").unwrap();
    }
    // A request with clone ids reads a folder's allocation as `stat` does,
    // and one without as `getattrlist` makes it up.
    for (label, clones) in [("clones", true), ("no clones", false)] {
        let opts = WalkOptions {
            clones,
            ..WalkOptions::default()
        };
        let (entries, _) = walk_paths(&MacProvider::new(), &root, &opts);
        let mut total = 0;
        for (path, entry) in &entries {
            let st = lstat(path);
            assert_eq!(
                entry.allocated,
                u64::try_from(st.st_blocks).unwrap() * 512,
                "{label}: {path:?}"
            );
            if entry.kind == Kind::Dir {
                assert_eq!(entry.allocated, 0, "{label}: {path:?}");
                assert_eq!(entry.share, Share::None, "{label}: {path:?}");
            }
            total += entry.allocated;
        }
        assert_eq!(entries.len(), 305, "{label}");
        assert_eq!(total, du_bytes(&env, &root), "{label}");
    }
    // As if a walk this thread made before had met another volume under the
    // image's device number: a walk looks the device up afresh, its root
    // read by path or held (as `scan` and `clean` hold theirs), and the root
    // folder holds no blocks still.
    let dev = {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(&root).unwrap().dev()
    };
    let parent = crate::CheckedDir::open(&mount).unwrap();
    for held in [false, true] {
        bulk::assume_folder_blocks(dev, true);
        let opts = WalkOptions {
            clones: false,
            held_root: held
                .then(|| std::sync::Arc::new(parent.hold(std::ffi::OsStr::new("t")).unwrap())),
            ..WalkOptions::default()
        };
        let (entries, _) = walk_paths(&MacProvider::new(), &root, &opts);
        assert_eq!(entries[&root].allocated, 0, "held: {held}");
    }
    drop(parent);
    drop(detach);
}

/// P5-WALK-19: on HFS+, a folder with three hard links (as Time Machine
/// links a folder that did not change) is read once, through its first
/// link in the scan's order; the others are listed, and the walk's total
/// is `du`'s, on every run. On an image the user attached (mounted without
/// owners) linking a folder needs no root.
#[test]
#[ignore = "links folders on an HFS+ image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_19_macos_a_hard_linked_folder_is_read_once() {
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: needs DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let env = TestEnv::new();
    let work = std::fs::canonicalize(env.tmp_dir()).unwrap().join("hfs");
    let mount = work.join("mnt");
    let detach = hfs_image(&env, &work, &mount);
    let root = mount.join("backups");
    let folder = root.join("b1/data");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    std::fs::write(folder.join("f"), vec![1u8; 2000 * 1024]).unwrap();
    std::fs::write(folder.join("sub/g"), vec![1u8; 100 * 1024]).unwrap();
    for later in ["b2", "b3"] {
        std::fs::create_dir_all(root.join(later)).unwrap();
        std::fs::hard_link(&folder, root.join(later).join("data")).unwrap();
    }
    let opts = WalkOptions::default();
    let mut first = None;
    for threads in 1..=4 {
        for _ in 0..3 {
            let opts = WalkOptions {
                threads,
                ..opts.clone()
            };
            let provider = MacProvider::new();
            let mut dirs: BTreeMap<crate::DirId, PathBuf> = BTreeMap::new();
            let mut entries: BTreeMap<PathBuf, Entry> = BTreeMap::new();
            let mut listed = Vec::new();
            walk_with(&provider, &root, &opts, |event| match event {
                ScanEvent::Entry(entry) => {
                    let path = if entry.dir == Some(crate::DirId::ROOT) {
                        root.clone()
                    } else {
                        dirs[&entry.parent].join(entry.name.as_os_str())
                    };
                    if let Some(id) = entry.dir {
                        dirs.insert(id, path.clone());
                    }
                    entries.insert(path, entry);
                }
                ScanEvent::Skipped { dir, reason, .. } => {
                    listed.push((dirs[&dir].clone(), reason.as_str()));
                }
                _ => {}
            })
            .unwrap();
            listed.sort();
            for link in ["b1/data", "b2/data", "b3/data"] {
                let entry = &entries[&root.join(link)];
                assert_eq!((entry.nlink, entry.share), (3, Share::Hardlink), "{link}");
            }
            assert_eq!(
                listed,
                [
                    (root.join("b2/data"), "later_link"),
                    (root.join("b3/data"), "later_link")
                ]
            );
            assert!(entries.contains_key(&folder.join("sub/g")));
            assert!(
                !entries
                    .keys()
                    .any(|path| path.starts_with(root.join("b2/data/sub")))
            );
            let total: u64 = entries
                .iter()
                .filter(|(path, _)| !listed.iter().any(|(link, _)| link == *path))
                .map(|(_, entry)| entry.allocated)
                .sum();
            assert_eq!(total, du_bytes(&env, &root), "{threads} threads");
            let paths: Vec<PathBuf> = entries.into_keys().collect();
            match &first {
                None => first = Some(paths),
                Some(first) => assert_eq!(&paths, first, "{threads} threads"),
            }
        }
    }
    drop(detach);
}

/// A folder that gains a hard link once the plan has been made stays with
/// everything in it, and so does every folder above it in the item: the item
/// itself linked, a folder in it, and one linked while the item is being
/// emptied, before that folder is opened. What the other link leads to is
/// untouched, and a folder with one link goes as it did.
#[test]
#[ignore = "links folders on an HFS+ image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_core_28b_macos_a_folder_linked_since_the_plan_is_not_emptied() {
    use std::os::unix::fs::MetadataExt as _;

    use crate::platform::posix::unlink::hook;
    use crate::{CheckedDir, RemoveError};

    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: needs DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let env = TestEnv::new();
    let work = std::fs::canonicalize(env.tmp_dir()).unwrap().join("hfs");
    let mount = work.join("mnt");
    let detach = hfs_image(&env, &work, &mount);
    let root = mount.join("t");
    // HFS+ links a folder only into another folder than its own.
    let elsewhere = mount.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let made = |name: &str| {
        let item = root.join(name);
        std::fs::create_dir_all(item.join("sub/deep")).unwrap();
        for file in ["sub/f", "sub/deep/g"] {
            std::fs::write(item.join(file), vec![1u8; 8192]).unwrap();
        }
        let meta = std::fs::symlink_metadata(&item).unwrap();
        (item, (meta.dev(), meta.ino()))
    };
    let removed = |name: &str, planned: (u64, u64)| {
        let parent = CheckedDir::open(&root).unwrap();
        crate::remove_dir_checked(&parent, std::ffi::OsStr::new(name), planned, &mut 0)
    };
    // The item, and a folder in it, each linked once the item was read.
    for (name, within) in [("item", None), ("holds", Some("sub"))] {
        let (item, planned) = made(name);
        let folder = within.map_or_else(|| item.clone(), |sub| item.join(sub));
        let other = elsewhere.join(name);
        std::fs::hard_link(&folder, &other).unwrap();
        let err = removed(name, planned).unwrap_err();
        assert!(
            matches!(&err, RemoveError::Linked { path } if *path == folder),
            "{name}: {err:?}"
        );
        for file in ["sub/f", "sub/deep/g"] {
            assert!(item.join(file).exists(), "{name}: {file}");
        }
        assert_eq!(
            std::fs::read_dir(&other).unwrap().count(),
            std::fs::read_dir(&folder).unwrap().count(),
            "{name}"
        );
    }
    // Linked while the item is emptied: before the folder is opened.
    let (item, planned) = made("during");
    let (folder, other) = (item.join("sub"), elsewhere.join("during"));
    let linked = {
        let (folder, other) = (folder.clone(), other.clone());
        hook::on_step(move |path| {
            if path == folder && !other.exists() {
                std::fs::hard_link(&folder, &other).unwrap();
            }
        })
    };
    let err = removed("during", planned).unwrap_err();
    drop(linked);
    assert!(
        matches!(&err, RemoveError::Linked { path } if *path == folder),
        "{err:?}"
    );
    assert!(other.join("f").exists() && other.join("deep/g").exists());
    // One link each: all of it goes.
    let (item, planned) = made("single");
    removed("single", planned).unwrap();
    assert!(!item.exists());
    drop(detach);
}

#[test]
fn p5_core_21_each_volume_says_how_reads_move_its_access_times() {
    use super::volume::{atime_updates, options};
    use crate::AtimeUpdates;
    let flag = |value: libc::c_int| value.cast_unsigned();
    // `MNT_STRICTATIME` of <sys/mount.h>.
    let strict = 0x8000_0000;
    // macOS's default: only the first read after a change moves it.
    assert_eq!(
        atime_updates(flag(libc::MNT_LOCAL)),
        AtimeUpdates::FirstRead
    );
    assert_eq!(atime_updates(strict), AtimeUpdates::EveryRead);
    assert!(options(strict).contains(&"strictatime".to_owned()));
    assert!(!options(flag(libc::MNT_LOCAL)).contains(&"strictatime".to_owned()));
    assert_eq!(atime_updates(flag(libc::MNT_NOATIME)), AtimeUpdates::Never);
    // Read-only: no read moves it, whatever else the flags say.
    assert_eq!(
        atime_updates(flag(libc::MNT_RDONLY) | strict),
        AtimeUpdates::Never
    );
    // Every volume record carries it, from the provider and from the
    // kernel's record of its mounts alike, and says what its flags say.
    let said = |volume: &crate::VolumeInfo| {
        let fact = volume.atime_updates.expect("the fact is read");
        assert_eq!(
            fact == AtimeUpdates::Never,
            volume.read_only || volume.options.iter().any(|o| o == "noatime"),
            "{volume:?}"
        );
        assert_eq!(
            fact == AtimeUpdates::EveryRead,
            !volume.read_only && volume.options.iter().any(|o| o == "strictatime"),
            "{volume:?}"
        );
    };
    let env = TestEnv::new();
    let tmp = env.tmp_dir().canonicalize().unwrap();
    for volume in [volume_of(&tmp), volume_of(Path::new("/"))] {
        said(&volume);
        // The provider leaves the device for the walk to fill in.
        let dev = bulk::dev(lstat(&volume.mount_point).st_dev);
        said(&super::volume::mount_info(&volume.mount_point, dev).unwrap());
    }
}

#[test]
fn p5_core_21_macos_classes_9p_virtiofs_and_tmpfs_as_linux_does() {
    use super::volume::class;
    use crate::VolumeClass;
    // As linux/mounts.rs classes them.
    assert_eq!(class("9p"), VolumeClass::Network);
    assert_eq!(class("virtiofs"), VolumeClass::Network);
    assert_eq!(class("tmpfs"), VolumeClass::Memory);
    // Xsan's shared storage, as Linux classes cluster filesystems; a nullfs
    // mount, which shows another directory, as the local volume it shows.
    assert_eq!(class("acfs"), VolumeClass::Network);
    assert_eq!(class("nullfs"), VolumeClass::Local);
}

#[test]
fn p5_core_21_macos_a_mount_point_is_a_mount_root() {
    // A record read by name of a directory the system calls a mount point.
    let request = Request::single(&WalkOptions::default());
    let record = Packed::dir(b"mnt", libc::DIR_MNTSTATUS_MNTPOINT).bytes(&request);
    let Decoded::Entry(mnt) = bulk::parse(&record, &request).unwrap().decode(&request) else {
        panic!("not an entry");
    };
    assert_eq!(mnt.boundary, Boundary::Mount);
    assert!(mnt.flags.contains(Flags::MOUNT_ROOT), "{:?}", mnt.flags);
    let record = Packed::dir(b"sub", 0).bytes(&request);
    let Decoded::Entry(sub) = bulk::parse(&record, &request).unwrap().decode(&request) else {
        panic!("not an entry");
    };
    assert!(!sub.flags.contains(Flags::MOUNT_ROOT), "{:?}", sub.flags);
    // And as the walk reads /: devfs is mounted on /dev, which a bulk read
    // reads again by name; a directory beside it is no mount.
    let slash = read_one("/", 0);
    let dev = slash.iter().find(|e| e.name.as_bytes() == b"dev").unwrap();
    assert_eq!(dev.boundary, Boundary::Mount);
    assert!(dev.flags.contains(Flags::MOUNT_ROOT), "{:?}", dev.flags);
    let system = slash
        .iter()
        .find(|e| e.name.as_bytes() == b"System")
        .unwrap();
    assert!(
        !system.flags.contains(Flags::MOUNT_ROOT),
        "{:?}",
        system.flags
    );
}
