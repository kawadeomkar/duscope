//! The fallback provider: `readdir` and one `fstatat(AT_SYMLINK_NOFOLLOW)`
//! per entry, on both platforms, and on Linux one `statx` more for each
//! directory. It fills the same `Entry` fields as the platform providers,
//! less what only their calls report: the mount id and the attribute flags
//! on Linux, the clone ids on macOS. macOS reads a filesystem that refuses
//! bulk reads through it.
//!
//! On macOS it reads no clone ids or extended flags, which only
//! `getattrlist` returns: the filesystems that refuse bulk reads (SMB,
//! FUSE) have none.
//!
//! On Linux an entry's mount id comes from the mount table, by its path,
//! checked against the entry's device so that a filesystem mounted during
//! the walk is the mount it is (`Mounts::fill_mnt_id`). `fstatat` reads an
//! automount point not yet triggered (an NFS submount, debugfs's `tracing`)
//! without triggering it, but as the plain directory it is until something
//! is mounted there, on its directory's device and mount; one `statx` of
//! each directory, which does not trigger it either, reads the point's mark
//! (`automount_point`), so the walk leaves the point unopened, as it does
//! with the platform provider, unless asked to enter it.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;

use crate::platform::posix;
use crate::{
    DirHandle, Entry, MountPoint, NameRef, Provider, STAT_BATCH, ScanError, VolumeInfo, WalkOptions,
};

#[cfg(target_os = "linux")]
use super::linux::{Mounts, automount_point, from_stat, mount_table, untriggered_automount};
#[cfg(target_os = "macos")]
use super::macos::{from_stat, mount_info, mounts, volume};
#[cfg(target_os = "linux")]
use crate::{Boundary, Kind};

/// The fallback provider.
#[derive(Debug, Default)]
pub(crate) struct FallbackProvider {
    /// The mount table, read for this walk: `stat` reports no mount id.
    #[cfg(target_os = "linux")]
    mounts: Mounts,
}

impl Provider for FallbackProvider {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let mut later = Vec::new();
        self.read_dir_split(dir, opts, out, errs, &mut later)?;
        if later.is_empty() {
            Ok(())
        } else {
            self.stat_names(dir, &later, opts, out, errs)
        }
    }

    /// Lists the directory, reads the first 1,024 entries here and leaves
    /// the rest for stat batches on any worker, as the Linux provider does.
    fn read_dir_split(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
    ) -> io::Result<()> {
        let fd = posix::open_handle(dir)?;
        self.read_open(fd.as_fd(), dir, opts, out, errs, later)
    }

    fn stat_names(
        &self,
        dir: &DirHandle,
        names: &[NameRef],
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let fd = posix::reopen(dir)?;
        self.read_names(fd.as_fd(), dir, names.iter().cloned(), opts, out, errs);
        Ok(())
    }

    /// Clone ids are read only on APFS; on Linux, `explain --clones` finds
    /// shared extents on demand.
    fn clones_unavailable(&self, _opts: &WalkOptions) -> bool {
        true
    }

    /// As the Linux provider reads it: the point's mark, read by
    /// `automount_point` for each directory.
    #[cfg(target_os = "linux")]
    fn untriggered_automount(&self, entry: &Entry) -> bool {
        untriggered_automount(entry)
    }

    #[cfg(target_os = "linux")]
    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.mounts.volume(path)
    }

    #[cfg(target_os = "macos")]
    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        volume(path)
    }

    #[cfg(target_os = "linux")]
    fn mount_info(&self, path: &Path, _dev: u64) -> io::Result<VolumeInfo> {
        self.mounts.mount_info(path)
    }

    #[cfg(target_os = "macos")]
    fn mount_info(&self, path: &Path, dev: u64) -> io::Result<VolumeInfo> {
        mount_info(path, dev)
    }

    #[cfg(target_os = "linux")]
    fn mounts(&self, _dir: &Path) -> io::Result<Vec<MountPoint>> {
        mount_table()
    }

    #[cfg(target_os = "macos")]
    fn mounts(&self, dir: &Path) -> io::Result<Vec<MountPoint>> {
        mounts(dir)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        let name = NameRef::from(path.file_name().unwrap_or(path.as_os_str()));
        #[allow(unused_mut)] // only Linux fills in the mount id
        let mut entry = from_stat(name, &posix::lstat(&posix::c_path(path)?)?, opts.attrs);
        #[cfg(target_os = "linux")]
        {
            entry.mnt_id = self.mounts.mnt_id_of(path);
        }
        Ok(entry)
    }

    /// The platform provider's default, so the two compare like for like,
    /// taken from the platform provider so it has one home.
    fn default_threads(&self) -> usize {
        super::native().map_or(1, |native| native.default_threads())
    }
}

impl FallbackProvider {
    /// Lists the directory open on `fd` through that descriptor, reads the
    /// first 1,024 entries and leaves the rest in `later`. The macOS
    /// provider calls it with the descriptor its refused bulk read was made
    /// on, so the directory is never opened by path a second time.
    pub(crate) fn read_open(
        &self,
        fd: BorrowedFd<'_>,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
    ) -> io::Result<()> {
        let mut names = posix::walk_names(fd, dir, errs)?;
        if names.len() > STAT_BATCH {
            later.extend(names.drain(STAT_BATCH..));
        }
        self.read_names(fd, dir, names, opts, out, errs);
        Ok(())
    }

    /// Reads `names` in the directory open on `fd`: an entry or an error
    /// each, each name moving into its entry or error.
    // Only Linux reads the mount table.
    #[cfg_attr(not(target_os = "linux"), allow(clippy::unused_self))]
    fn read_names(
        &self,
        fd: BorrowedFd<'_>,
        dir: &DirHandle,
        names: impl IntoIterator<Item = NameRef>,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) {
        for name in names {
            match posix::with_c_name(name.as_bytes(), |c_name| posix::lstat_at(fd, c_name)) {
                Ok(stat) => {
                    #[allow(unused_mut)] // only Linux fills in the mount id
                    let mut entry = from_stat(name, &stat, opts.attrs);
                    #[cfg(target_os = "linux")]
                    {
                        self.mounts.fill_mnt_id(&mut entry, dir, fd);
                        if entry.kind == Kind::Dir && automount_point(fd, &entry.name) {
                            entry.boundary = Boundary::Mount;
                        }
                    }
                    out.push(entry);
                }
                Err(e) => errs.push(ScanError {
                    dir: dir.id(),
                    name,
                    errno: e.raw_os_error().unwrap_or(crate::EIO),
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! P1-WALK-04: the platform provider and the fallback provider read the
    //! fixture tree the same.

    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use std::os::fd::AsFd;

    use duscope_testkit::TestEnv;

    use super::FallbackProvider;
    use crate::platform::posix;
    use crate::{
        Boundary, DirId, Entry, Flags, Kind, Provider, ScanEvent, Share, WalkOptions, walk,
        walk_with,
    };

    /// What a walk saw: entries by path, scan errors by path, and the
    /// directories that closed with an error.
    #[derive(Debug, PartialEq, Eq)]
    struct Seen {
        entries: BTreeMap<PathBuf, Entry>,
        errors: BTreeMap<PathBuf, i32>,
        unreadable: BTreeMap<PathBuf, i32>,
    }

    /// The walk of `root`, with each entry reduced to what both providers
    /// report: the directory ids (scan order), and the fields only the
    /// platform's own calls fill.
    fn seen(provider: &dyn Provider, root: &Path, opts: &WalkOptions) -> Seen {
        let mut dirs: BTreeMap<DirId, PathBuf> = BTreeMap::new();
        let mut seen = Seen {
            entries: BTreeMap::new(),
            errors: BTreeMap::new(),
            unreadable: BTreeMap::new(),
        };
        walk_with(provider, root, opts, |event| match event {
            ScanEvent::Entry(entry) => {
                let path = if entry.dir == Some(DirId::ROOT) {
                    root.to_owned()
                } else {
                    dirs[&entry.parent].join(entry.name.as_os_str())
                };
                if let Some(id) = entry.dir {
                    dirs.insert(id, path.clone());
                }
                seen.entries.insert(path, comparable(entry));
            }
            ScanEvent::Error(error) => {
                seen.errors
                    .insert(dirs[&error.dir].join(error.name.as_os_str()), error.errno);
            }
            ScanEvent::DirClosed {
                dir,
                errno: Some(errno),
            } => {
                seen.unreadable.insert(dirs[&dir].clone(), errno);
            }
            _ => {}
        })
        .unwrap();
        seen
    }

    /// An entry without what differs between the providers by design.
    fn comparable(entry: Entry) -> Entry {
        let mut entry = Entry {
            parent: DirId::ROOT,
            dir: entry.dir.map(|_| DirId::ROOT),
            ..entry
        };
        if cfg!(target_os = "linux") {
            // stat carries neither the mount id nor statx's attributes.
            entry.mnt_id = 0;
            entry.flags.remove(Flags::COMPRESSED | Flags::MOUNT_ROOT);
            if entry.boundary == Boundary::Mount {
                entry.boundary = Boundary::None;
            }
        }
        if cfg!(target_os = "macos") {
            // stat names no volume, so the fallback's mount id is the
            // volume group's shared device; the bulk read's is the
            // volume's own device (FSOPT_RETURN_REALDEV).
            entry.mnt_id = 0;
            // ATTR_DIR_LINKCOUNT counts a directory's hard links (1 on
            // APFS); st_nlink also counts its subdirectories.
            if entry.kind == Kind::Dir {
                entry.nlink = 0;
            }
            // stat carries neither clone ids nor the extended flags.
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
    }

    #[test]
    fn p1_walk_04_the_providers_read_the_fixture_tree_the_same() {
        let env = TestEnv::new();
        let root = env.fixtures().root();
        let opts = WalkOptions {
            threads: 4,
            ..WalkOptions::default()
        };
        let native = crate::platform::native().unwrap();
        let native = seen(&*native, &root, &opts);
        let fallback = seen(&FallbackProvider::default(), &root, &opts);
        assert!(native.entries.len() > 100_000);
        assert_eq!(native.entries.len(), fallback.entries.len());
        for (path, entry) in &native.entries {
            assert_eq!(Some(entry), fallback.entries.get(path), "{path:?}");
        }
        assert_eq!(native.errors, fallback.errors);
        assert_eq!(native.unreadable, fallback.unreadable);
    }

    #[test]
    fn p1_walk_04_walk_reads_through_the_fallback_when_asked() {
        let env = TestEnv::new();
        let root = env.fixtures().case_root("deep-path");
        let opts = WalkOptions {
            fallback: true,
            ..WalkOptions::default()
        };
        let mut entries = Vec::new();
        let (_, stats_before, _) = crate::platform::posix::calls::now();
        walk(&root, &opts, |event| {
            if let ScanEvent::Entry(entry) = event {
                entries.push(entry);
            }
        })
        .unwrap();
        let (_, stats_after, _) = crate::platform::posix::calls::now();
        assert!(entries.len() > 200);
        // What only the fallback does: read the root with lstat on this
        // thread (Linux reads it with statx otherwise), and report st_nlink
        // for a directory with a subdirectory (macOS).
        if cfg!(target_os = "linux") {
            assert_eq!(stats_after - stats_before, 1);
        } else {
            assert!(entries.iter().any(|e| e.kind == Kind::Dir && e.nlink >= 3));
        }
    }

    #[test]
    fn p1_walk_04_the_fallback_threads_follow_the_platform_provider() {
        let native = crate::platform::native().unwrap();
        assert_eq!(
            FallbackProvider::default().default_threads(),
            native.default_threads()
        );
    }

    #[test]
    fn p1_walk_04_a_directory_is_listed_through_its_open_descriptor() {
        // The directory is swapped for another after it was opened: the
        // listing and every entry still come from the one opened.
        let env = TestEnv::new();
        let dir = env.tmp_dir().join("swapped");
        std::fs::create_dir(&dir).unwrap();
        for name in ["a", "b"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let fd = posix::open_dir(&dir).unwrap();
        std::fs::rename(&dir, env.tmp_dir().join("moved")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("c"), "c").unwrap();
        let handle = crate::DirHandle::detached(dir, 0);
        let (mut out, mut errs, mut later) = (Vec::new(), Vec::new(), Vec::new());
        let opts = WalkOptions::default();
        FallbackProvider::default()
            .read_open(fd.as_fd(), &handle, &opts, &mut out, &mut errs, &mut later)
            .unwrap();
        let mut names: Vec<&[u8]> = out.iter().map(|e| e.name.as_bytes()).collect();
        names.sort_unstable();
        assert_eq!(names, [b"a", b"b"]);
        assert!(errs.is_empty() && later.is_empty());
    }
}
