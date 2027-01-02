//! The duscope scanner: a work-stealing directory walker and the per-platform
//! providers that fill its entry records.
//!
//! [`walk`] reads a tree with this platform's provider and delivers
//! [`ScanEvent`]s to a sink on the calling thread; [`walk_with`] does the same
//! with any [`Provider`], such as the in-memory [`MemProvider`] tests use. One
//! directory read is the unit of parallel work. The worker pool is vendored
//! from dua-core (`scheduler.rs`); the providers are duscope's own.
//!
//! This crate is an implementation detail of the `duscope` binary and promises
//! no API stability at any version.

// Denied rather than forbidden so that `src/platform/` alone can opt back in
// for its FFI; every other crate forbids `unsafe` outright.
#![deny(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod counters;
mod entry;
mod errors;
mod excludes;
pub mod fsevents;
pub mod glob;
mod mem;
mod names;
mod options;
mod platform;
mod scheduler;
#[cfg(test)]
mod tests;

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet, hash_map};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::num::NonZeroUsize;
use std::panic;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crossbeam_deque::Worker;
use crossbeam_utils::CachePadded;

pub use counters::{WalkPhases, WorkerCounts};
pub use entry::{
    AtimeUpdates, Boundary, DirId, Entry, EntryStat, Extents, Flags, FsEventsMark, FullAttrs, Kind,
    MountPoint, NameRef, Normalization, ScanEvent, Share, Skip, VolumeClass, VolumeInfo,
};
pub use errors::{FsEventsError, RemoveError, ScanError, TrashError, WalkError};
pub use excludes::{
    IgnoreRules, LINE_BYTES, Past, RefusedLine, STAR_STARS, Stopped, deciding, refused_line,
};
pub use mem::MemProvider;
pub use options::{Attrs, CONTAINERS, CacheRule, Counters, WalkOptions};
pub use platform::{CheckedDir, HeldRoot, InterruptWatch, SaveWatch};

use counters::{Flushing, Slot, Timer};
use excludes::Excludes;
use scheduler::PoolShared;

/// Reads directories for a walk: one implementation per platform, plus the
/// fallback and [`MemProvider`].
pub trait Provider: Send + Sync {
    /// Reads `dir`, appending an entry to `out` for each child and an error to
    /// `errs` for each child that was listed but could not be read. The walk
    /// sets each entry's `parent` and `dir` and each error's `dir`.
    ///
    /// # Errors
    ///
    /// An `Err` means the directory itself could not be read: the walk
    /// discards whatever was appended and closes the directory with the
    /// error's number.
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()>;

    /// Reads `dir` as [`read_dir`](Provider::read_dir) does, but may list
    /// some children by name alone and leave them in `later`. The walk reads
    /// those with [`stat_names`](Provider::stat_names) in batches of 1,024
    /// that any worker can take, so one wide directory keeps every worker
    /// busy. The default leaves nothing for later.
    ///
    /// # Errors
    ///
    /// The error of reading the directory itself, as for
    /// [`read_dir`](Provider::read_dir).
    fn read_dir_split(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
    ) -> io::Result<()> {
        let _ = later;
        self.read_dir(dir, opts, out, errs)
    }

    /// Reads `dir` as [`read_dir_split`](Provider::read_dir_split) does, and
    /// may hand the walk what it has read so far by calling `flush` before
    /// the directory is read whole, so a directory of a million entries is
    /// never held whole. At each call the walk takes everything in `out` and
    /// `errs`, and the names in `later` in whole batches of 1,024; the rest
    /// stay in `later` for the next call or the end of the read. An `Err`
    /// after a flush leaves what was flushed counted: the directory closes
    /// with the error, or is reported vanished, after some of its entries.
    /// The default reads the directory whole.
    fn read_dir_streaming(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
        flush: &mut Flush<'_>,
    ) -> io::Result<()> {
        let _ = flush;
        self.read_dir_split(dir, opts, out, errs, later)
    }

    /// Reads `names`, children of `dir` that
    /// [`read_dir_split`](Provider::read_dir_split) left for later, appending
    /// an entry or an error for each. An `Err` means `dir` itself could not be
    /// opened, and the walk records the error against every name.
    ///
    /// A provider that leaves nothing for later need not implement it; the
    /// default fails with `ErrorKind::Unsupported`.
    ///
    /// # Errors
    ///
    /// The error of opening `dir` again; a name that cannot be read is an
    /// error in `errs`, not an `Err`.
    fn stat_names(
        &self,
        dir: &DirHandle,
        names: &[NameRef],
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let _ = (dir, names, opts, out, errs);
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Whether its reads time listing a directory apart from reading its
    /// entries' attributes when [`WalkOptions::counters`] is on. A provider
    /// that does adds the two times to its worker's figures as it reads; the
    /// default, for one that cannot tell them apart, does not. A provider
    /// that wraps another forwards it.
    fn times_listing(&self) -> bool {
        false
    }

    /// Whether the walk lists `entry`, a directory just read from `dir`,
    /// without entering it, and why. The default enters every directory.
    fn skip(&self, dir: &DirHandle, entry: &Entry, opts: &WalkOptions) -> Option<Skip> {
        let _ = (dir, entry, opts);
        None
    }

    /// The mount id of a volume that `-x` keeps a walk of `root` on beside
    /// the root's own, asked once as the walk starts: on macOS the Data
    /// volume, for a root that holds every firmlink of the System volume
    /// (`/`), where the volume group shows its two volumes as one tree.
    /// `None` for any other root, and on other platforms. The default
    /// answers from the system's own layout, as a provider that wraps
    /// another would by forwarding it.
    fn joined_volume(&self, root: &Path) -> Option<u64> {
        platform::joined_volume(root)
    }

    /// Whether `entry`, a directory just read, is an automount point not yet
    /// triggered: it still carries its parent's mount, and opening it would
    /// mount another filesystem on it. The walk enters one only under
    /// `--include-network` without `-x`, reads no mount table for it, and
    /// marks the [`ScanEvent::Skipped`] of one it does not enter. A
    /// provider that wraps another forwards it. The default: never.
    fn untriggered_automount(&self, entry: &Entry) -> bool {
        let _ = entry;
        false
    }

    /// Whether `--clones` was asked of a filesystem that has no clone ids,
    /// for the `clones_unavailable` warning; asked once the walk is done.
    /// The default: never.
    fn clones_unavailable(&self, opts: &WalkOptions) -> bool {
        let _ = opts;
        false
    }

    /// The volume holding `path`.
    ///
    /// # Errors
    ///
    /// The error of reading the volume of `path`.
    fn volume(&self, path: &Path) -> io::Result<VolumeInfo>;

    /// The volume mounted at `path`, whose entry reports the device `dev`,
    /// read where the platform can without touching the mounted filesystem:
    /// the walk classifies a mount with it before deciding whether to
    /// enter, so a dead network mount it leaves alone is never asked for
    /// its sizes. A provider may find the mount by `dev`, which holds
    /// however the walk spelled the path. The default is
    /// [`volume`](Provider::volume).
    ///
    /// # Errors
    ///
    /// The error of reading the mount table, or the mount point when the
    /// table does not have it.
    fn mount_info(&self, path: &Path, dev: u64) -> io::Result<VolumeInfo> {
        let _ = dev;
        self.volume(path)
    }

    /// Every mount the system's mount table lists, read once, without
    /// asking any mounted filesystem: a mount below `dir` once for each path
    /// it has there, spelled as `dir` is (on macOS a directory of the Data
    /// volume has one through a firmlink and one under the volume's mount
    /// point, and the table records a mount by the one it was mounted at),
    /// any other as the table spells it. A stack of mounts on one point is
    /// listed once for each. Mounting a volume changes no directory a
    /// change history records, so an incremental rescan compares the mounts
    /// below its root with the volumes its saved scan entered. A provider
    /// that wraps another forwards it. The default, for one that reads no
    /// mount table, fails with `ErrorKind::Unsupported`.
    ///
    /// # Errors
    ///
    /// The error of reading the table.
    fn mounts(&self, dir: &Path) -> io::Result<Vec<MountPoint>> {
        let _ = dir;
        Err(io::ErrorKind::Unsupported.into())
    }

    /// The entry of the walk root itself, not following a final symlink. Its
    /// name is the path's last component, or the whole path when it has none
    /// (`/`).
    ///
    /// # Errors
    ///
    /// The error of reading `path`, which ends the walk before it starts.
    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry>;

    /// Where the symbolic link at `path` leads, every link on the way
    /// followed, and the entry there, for `--follow-symlinks`; a directory
    /// reached this way is read through that path, since directories are
    /// opened without following links. The default resolves the path
    /// (`realpath`) and reads the result as [`root`](Provider::root) does: an
    /// `ELOOP` from a link that leads to itself, an `ENOENT` from one that
    /// leads nowhere.
    fn follow(&self, path: &Path, opts: &WalkOptions) -> io::Result<(PathBuf, Entry)> {
        let real = std::fs::canonicalize(path)?;
        let entry = self.root(&real, opts)?;
        Ok((real, entry))
    }

    /// Whether the directory at `dir` holds a valid `CACHEDIR.TAG` (the
    /// 43-byte signature, in a regular file that is not a link), for
    /// `--exclude-caches`. The default reads the file system, the one read of
    /// a file's contents the scanner makes.
    fn cachedir_tag(&self, dir: &Path) -> bool {
        platform::cachedir_tag(dir)
    }

    /// Called on each walk worker as it starts, before its first read, for
    /// what a worker thread asks of the system: on macOS a `QoS` class, so a
    /// scan started from a context that lowers it is not held to the
    /// efficiency cores (DEV-217). A provider that wraps another forwards
    /// it. The default: nothing.
    fn worker_started(&self) {}

    /// The regular files below `under` that a process of the scanning user
    /// holds open for writing, by path. A platform whose change history
    /// reports a file's new contents only when the file is closed (macOS's
    /// `FSEvents`) lists them, so an incremental rescan reads their
    /// directories again (DEV-214); it opens none of them. A provider that
    /// wraps another forwards it. The default: none.
    fn open_for_write(&self, under: &Path) -> Vec<PathBuf> {
        let _ = under;
        Vec::new()
    }

    /// The workers a walk runs when [`WalkOptions::threads`] is 0: twice the
    /// logical CPUs, clamped to 4..=32 (D40). bench-linux's thread sweep,
    /// `bench/results/thread-sweep-linux-x86_64.json` (P1-BENCH-01), holds it
    /// to the rule's bound: its 20 threads ran warm T1 within 5% of the best
    /// (0.243 s against 12 threads' 0.235 s), where the fixed count the rule
    /// rounds to, 8, ran 13% slower. Linux machines span 2 to 64 cores, so the
    /// count scales with them instead (DEV-54). The macOS provider's fixed
    /// count comes from bench-macos's sweep.
    fn default_threads(&self) -> usize {
        let cpus = thread::available_parallelism().map_or(1, NonZeroUsize::get);
        cpus.saturating_mul(2).clamp(4, 32)
    }
}

/// A directory the walk asks a provider to read. It keeps its parent's
/// handle, so the directories on its path can be walked back to the root,
/// and, while the walk keeps them, its parent's descriptor and its own (see
/// `platform::DirFd`).
///
/// It holds its name, not its path. Every directory above one being read
/// is kept alive by it, so a handle that held its path would make a chain
/// `n` levels deep hold about `n²` bytes; [`path`](DirHandle::path) builds
/// the path from the names when it is asked for.
#[allow(clippy::struct_excessive_bools)] // five facts of the directory, each yes or no
pub struct DirHandle {
    id: DirId,
    /// The name its parent listed it by: under `--follow-symlinks`, a
    /// link's own name. The root's is its entry's.
    name: NameRef,
    /// Where its path starts: the root's path as given, or for a directory
    /// reached through a link followed under `--follow-symlinks`, the
    /// link's resolved target. `None` for any other directory, whose path
    /// is its parent's joined with its name.
    base: Option<PathBuf>,
    depth: u32,
    dev: u64,
    ino: u64,
    mnt_id: u64,
    parent: Option<Arc<DirHandle>>,
    /// For a directory [`DEEP`] or more levels below the root, what the
    /// test for a directory on its path needs ([`DirHandle::on_path`]),
    /// shared with the deep directories below the same one `DEEP - 1`
    /// levels down; set by [`DirHandle::deepen`]. `None` above that depth.
    deep: Option<Arc<Deep>>,
    /// For a deep directory below the first deep level, a deep directory
    /// above it that the search for the one at a given depth
    /// ([`DirHandle::deep_at`]) can skip to: its parent, or as far up as its
    /// parent's own skip twice over when the two are as long (skew-binary
    /// jump pointers), so that the search passes a number of directories
    /// that grows with the logarithm of the distance. `None` elsewhere.
    jump: Option<Arc<DirHandle>>,
    /// The parent's descriptor, to open this directory relative to, until
    /// it is opened.
    parent_fd: Mutex<Option<Arc<platform::DirFd>>>,
    /// This directory's descriptor, from its first open until the walk has
    /// read the directory whole.
    fd: Mutex<Option<Arc<platform::DirFd>>>,
    /// Whether a walk under [`WalkOptions::held_root`] reads it: the
    /// volumes it holds are read through descriptors.
    checked: bool,
    /// Whether it is an automount point not yet triggered that the walk
    /// enters ([`Provider::untriggered_automount`]): opening it mounts
    /// another filesystem on it, whose root is what is read.
    automount: bool,
    /// Whether its listing read it as the root of a mount.
    mount_root: bool,
    /// Whether the mount it is on, as the walk met it, is an automounter's
    /// ([`platform::automounter`]): the names it lists can mount a
    /// filesystem when they are opened. The walk's root takes its volume's
    /// answer, a directory the walk crossed into its mount's, any other its
    /// parent's; an automount point not yet triggered is on none, since no
    /// automounter's own filesystem holds one
    /// ([`Provider::untriggered_automount`]).
    on_automounter: bool,
    /// Whether the walk reached it through a link followed under
    /// `--follow-symlinks`, or lies below a directory it reached so: each
    /// directory below such a link is read once ([`LinkedDirs`]).
    linked: bool,
}

impl DirHandle {
    /// The handle of `entry`, a directory numbered `id`, inside `parent`,
    /// whose descriptor it opens relative to when `parent_fd` holds it.
    /// `base` is where its path starts (the root's path, a followed link's
    /// resolved target), `None` below those.
    fn new(
        id: DirId,
        base: Option<PathBuf>,
        entry: &Entry,
        parent: Option<Arc<DirHandle>>,
        parent_fd: Option<Arc<platform::DirFd>>,
    ) -> DirHandle {
        DirHandle {
            id,
            name: entry.name.clone(),
            depth: parent.as_ref().map_or(0, |p| p.depth + 1),
            dev: entry.dev,
            ino: entry.ino,
            mnt_id: entry.mnt_id,
            deep: None,
            jump: None,
            checked: parent.as_ref().is_some_and(|p| p.checked),
            automount: false,
            mount_root: entry.flags.contains(Flags::MOUNT_ROOT),
            on_automounter: false,
            // Below the root, a base is where a followed link led.
            linked: parent.as_ref().is_some_and(|p| p.linked || base.is_some()),
            base,
            parent,
            parent_fd: Mutex::new(parent_fd),
            fd: Mutex::new(None),
        }
    }

    /// Takes the parent's descriptor, which only the first open uses.
    pub(crate) fn take_parent_fd(&self) -> Option<Arc<platform::DirFd>> {
        self.parent_fd
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// The directory's descriptor, while the walk keeps it.
    pub(crate) fn kept_fd(&self) -> Option<Arc<platform::DirFd>> {
        self.fd
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Keeps `fd`, the directory's descriptor, until it has been read whole.
    pub(crate) fn keep_fd(&self, fd: Arc<platform::DirFd>) {
        *self.fd.lock().unwrap_or_else(PoisonError::into_inner) = Some(fd);
    }

    /// Lets go of the directory's descriptor once it has been read whole;
    /// a subdirectory not yet opened still holds it. The root's is held
    /// for the whole walk: a directory whose parent's descriptor is not
    /// held is opened below it.
    fn release_fd(&self) {
        if self.parent.is_none() {
            return;
        }
        let fd = self
            .fd
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(fd);
    }

    /// The device and inode of the directory at `path` for a test's
    /// handle, as a listing would read them; zero when nothing is there.
    #[cfg(test)]
    fn ident_of(path: &Path) -> (u64, u64) {
        platform::ident_of_path(path)
    }

    /// A handle for tests: `path`, `depth` levels below a root, with a
    /// handle for each directory between them, each with the device and
    /// inode of the directory its path names now. A path with no last name
    /// to join (`/`, `a/..`) starts a path of its own, as the root does.
    #[cfg(test)]
    pub(crate) fn detached(path: impl Into<PathBuf>, depth: u32) -> DirHandle {
        let path = path.into();
        let parent = depth
            .checked_sub(1)
            .map(|up| Arc::new(DirHandle::detached(path.parent().unwrap_or(&path), up)));
        let (name, base) = match path.file_name() {
            Some(name) if parent.is_some() => (NameRef::from(name), None),
            name => (
                NameRef::from(name.unwrap_or(path.as_os_str())),
                Some(path.clone()),
            ),
        };
        let (dev, ino) = DirHandle::ident_of(&path);
        DirHandle {
            id: DirId::ROOT,
            name,
            base,
            depth,
            dev,
            ino,
            mnt_id: 0,
            deep: None,
            jump: None,
            parent,
            parent_fd: Mutex::new(None),
            fd: Mutex::new(None),
            checked: false,
            automount: false,
            mount_root: false,
            on_automounter: false,
            linked: false,
        }
    }

    /// A handle for tests: the directory `name` inside `parent`, with no
    /// device or inode (it is never opened).
    #[cfg(test)]
    pub(crate) fn below(parent: Arc<DirHandle>, name: &str) -> DirHandle {
        DirHandle {
            id: DirId::ROOT,
            name: NameRef::from(name),
            base: None,
            depth: parent.depth + 1,
            dev: 0,
            ino: 0,
            mnt_id: 0,
            deep: None,
            jump: None,
            parent: Some(parent),
            parent_fd: Mutex::new(None),
            fd: Mutex::new(None),
            checked: false,
            automount: false,
            mount_root: false,
            on_automounter: false,
            linked: false,
        }
    }

    /// The bytes this handle holds: its fields, the counts of its `Arc`,
    /// its name's bytes (counted even when held in place) and its base's
    /// heap. A new field is counted here.
    #[cfg(test)]
    pub(crate) fn footprint(&self) -> usize {
        2 * size_of::<usize>()
            + size_of::<DirHandle>()
            + self.name.as_bytes().len()
            + self.base.as_ref().map_or(0, PathBuf::capacity)
    }

    /// The directory's path relative to the root, `/`-separated, by the
    /// names the walk reached it through (a link followed under
    /// `--follow-symlinks` by its own name), for the globs and ignore
    /// rules; empty for the root. Built on each call, a step a level.
    fn rel(&self) -> Vec<u8> {
        let names: Vec<&[u8]> = self
            .ancestors()
            .take_while(|dir| dir.parent.is_some())
            .map(|dir| dir.name.as_bytes())
            .collect();
        let len = names.iter().map(|name| name.len() + 1).sum::<usize>();
        // Room for an entry's name after it, which `Rel` appends.
        let mut rel = Vec::with_capacity(len + NAME_ROOM);
        for (i, name) in names.iter().rev().enumerate() {
            if i > 0 {
                rel.push(b'/');
            }
            rel.extend_from_slice(name);
        }
        rel
    }

    /// The directory's device, as its entry reported it.
    #[must_use]
    pub fn dev(&self) -> u64 {
        self.dev
    }

    /// The directory's inode number, as its entry reported it.
    #[must_use]
    pub fn ino(&self) -> u64 {
        self.ino
    }

    /// The directory's mount id, as its entry reported it.
    #[must_use]
    pub fn mnt_id(&self) -> u64 {
        self.mnt_id
    }

    /// The parent directory's handle; `None` for the root.
    #[must_use]
    pub fn parent(&self) -> Option<&DirHandle> {
        self.parent.as_deref()
    }

    /// This directory and every directory above it, up to the root.
    pub fn ancestors(&self) -> impl Iterator<Item = &DirHandle> {
        std::iter::successors(Some(self), |dir| dir.parent())
    }

    /// Whether the directory `(dev, ino)` is this one or one above it: a
    /// bind mount of a directory on the path, which entering would loop
    /// ([`Skip::BindCycle`]), or the target of a link that loops so.
    ///
    /// It compares one by one the directories on the path down to
    /// `DEEP - 1` levels below the root, [`DEEP`] at most however deep this
    /// one lies. The deeper ones it finds by identity: the walk's table of
    /// the deep directories it holds ([`DeepDirs`]) gives the depth of each
    /// handle of `(dev, ino)`, and for each, the search for the deep
    /// directory on the path at that depth ([`DirHandle::deep_at`]) passes
    /// a number of directories that grows with the logarithm of the
    /// distance. Comparing each directory with every directory above it
    /// made the walk of a chain grow with the square of its depth.
    pub(crate) fn on_path(&self, dev: u64, ino: u64) -> bool {
        self.search((dev, ino), &mut 0)
    }

    /// [`on_path`](DirHandle::on_path), adding to `looked` each directory
    /// it looks at.
    fn search(&self, ident: DevIno, looked: &mut usize) -> bool {
        let mut is = |dir: &DirHandle| {
            *looked += 1;
            (dir.dev, dir.ino) == ident
        };
        let Some(deep) = self.deep.as_deref() else {
            return self.ancestors().any(&mut is);
        };
        if deep.anchor.ancestors().any(&mut is) {
            return true;
        }
        deep.held.any_depth(ident, |depth| {
            self.deep_at(depth, looked)
                .is_some_and(|dir| (dir.dev, dir.ino) == ident)
        })
    }

    /// The deep directory ([`DEEP`]) on this one's path `depth` levels
    /// below the root, this one included, through the skips
    /// ([`DirHandle::jump`]); `None` if there is none so deep and no deeper
    /// than this one. It adds to `looked` each directory it passes.
    fn deep_at(&self, depth: u32, looked: &mut usize) -> Option<&DirHandle> {
        let mut dir = self;
        while dir.depth > depth {
            *looked += 1;
            dir = match dir.jump.as_deref() {
                Some(jump) if jump.depth >= depth => jump,
                _ => dir
                    .parent
                    .as_deref()
                    .filter(|parent| parent.deep.is_some())?,
            };
        }
        (dir.depth == depth).then_some(dir)
    }

    /// Makes this handle, of a directory listed in `parent`, deep if it
    /// lies [`DEEP`] or more levels below the root: it shares its parent's
    /// [`Deep`] and skips from it ([`DirHandle::jump`]), or the first level
    /// down starts one with its parent as the anchor; and `held`, the
    /// walk's, holds its identity and depth until the handle is dropped.
    fn deepen(&mut self, parent: &Arc<DirHandle>, held: &Arc<DeepDirs>) {
        if self.depth < DEEP {
            return;
        }
        let deep = if let Some(deep) = &parent.deep {
            let once = parent.jump.as_ref().unwrap_or(parent);
            let twice = once.jump.as_ref().unwrap_or(once);
            let jump = if parent.depth - once.depth == once.depth - twice.depth {
                twice
            } else {
                parent
            };
            self.jump = Some(Arc::clone(jump));
            Arc::clone(deep)
        } else {
            Arc::new(Deep {
                held: Arc::clone(held),
                anchor: Arc::clone(parent),
            })
        };
        deep.held.hold((self.dev, self.ino), self.depth);
        self.deep = Some(deep);
    }

    /// The directory's id.
    #[must_use]
    pub fn id(&self) -> DirId {
        self.id
    }

    /// The name its parent listed it by: under `--follow-symlinks`, a
    /// link's own name, not its target's. The root's is its entry's: the
    /// path's last component, or the whole path when it has none (`/`).
    #[must_use]
    pub fn name(&self) -> &NameRef {
        &self.name
    }

    /// The directory's path, to open: the root as given joined with the
    /// names below it; below a link followed under `--follow-symlinks`, the
    /// link's resolved target joined with the names below that.
    ///
    /// It is built from the names on each call, a step a level, so a caller
    /// that needs it twice keeps it. The walk opens a directory relative to
    /// its parent's descriptor by its [`name`](DirHandle::name), and builds
    /// its path only to open it by path or to name it to the system.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        let mut names = Vec::new();
        let mut dir = self;
        let base = loop {
            if let Some(base) = &dir.base {
                break base.as_path();
            }
            names.push(dir.name.as_os_str());
            match dir.parent() {
                Some(parent) => dir = parent,
                None => break Path::new(""),
            }
        };
        let len = names
            .iter()
            .fold(base.as_os_str().len(), |len, name| len + 1 + name.len());
        let mut path = PathBuf::with_capacity(len);
        path.push(base);
        for name in names.iter().rev() {
            path.push(name);
        }
        path
    }

    /// How far below the root the directory is; the root is 0.
    #[must_use]
    pub fn depth(&self) -> u32 {
        self.depth
    }
}

/// The parents only this handle keeps are dropped one after another, in a
/// loop. Dropped as fields, each would drop its own parent inside its
/// drop, a stack frame a level, and the walk reads chains deeper than
/// `PATH_MAX` allows to name: a deep enough one would overflow a worker's
/// 2 MiB stack. [`Arc::into_inner`] hands a parent over only to the last
/// of its holders, even when two of its children are dropped at once on
/// two workers, so each parent is dropped once. A deep directory's
/// identity leaves the walk's table of them (`DeepDirs`) as its handle is
/// dropped, and its skip first, which the parent still holds above it.
impl Drop for DirHandle {
    fn drop(&mut self) {
        if let Some(deep) = &self.deep {
            deep.held.release((self.dev, self.ino), self.depth);
        }
        drop(self.jump.take());
        let mut next = self.parent.take();
        while let Some(mut parent) = next.and_then(Arc::into_inner) {
            next = parent.parent.take();
        }
    }
}

/// The parent by its id alone: a derived `Debug` would print every handle
/// up to the root, recursively.
impl fmt::Debug for DirHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirHandle")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("base", &self.base)
            .field("depth", &self.depth)
            .field("dev", &self.dev)
            .field("ino", &self.ino)
            .field("mnt_id", &self.mnt_id)
            .field("parent", &self.parent.as_ref().map(|parent| parent.id))
            .finish_non_exhaustive()
    }
}

/// How many levels below the root a directory lies from which it is deep:
/// the test for a directory on its path ([`DirHandle::on_path`]) compares
/// the directories above it down to `DEEP - 1` levels one by one, and
/// finds the deeper ones by identity ([`DeepDirs`]). Few trees reach this
/// depth, so most walks hold no deep directory.
const DEEP: u32 = 64;

/// What the deep directories ([`DEEP`]) below one directory `DEEP - 1`
/// levels down share.
struct Deep {
    /// The walk's deep directories.
    held: Arc<DeepDirs>,
    /// The directory `DEEP - 1` levels down above them: it, and each
    /// directory above it, are compared one by one.
    anchor: Arc<DirHandle>,
}

/// The identities, `(dev, ino)`, of the deep directories ([`DEEP`]) whose
/// handles the walk holds, with each handle's depth: a directory reached
/// twice at once, through a bind mount, a directory hard link or a link
/// followed under `--follow-symlinks`, is held twice. A handle holds its
/// parent's, so while a directory is read every directory above it is
/// held, and a deep one is found here at its depth.
///
/// The table is cut into shards by key as [`LinkedDirs`] is, each behind
/// its own lock.
struct DeepDirs {
    shards: Box<[Mutex<DeepShard>]>,
}

/// The deep directories of one shard of [`DeepDirs`], by the depths of
/// their handles.
#[derive(Default)]
struct DeepShard {
    /// One handle's depth for each directory held.
    first: HashMap<DevIno, u32>,
    /// The other handles' depths, for each directory held more than once.
    more: HashMap<DevIno, Vec<u32>>,
}

impl DeepDirs {
    /// The shards, as many as [`LinkedDirs`] has.
    const SHARDS: usize = 128;

    fn new() -> DeepDirs {
        DeepDirs {
            shards: (0..DeepDirs::SHARDS).map(|_| Mutex::default()).collect(),
        }
    }

    /// The shard `ident` is kept in, locked.
    fn shard(&self, ident: DevIno) -> std::sync::MutexGuard<'_, DeepShard> {
        let (dev, ino) = ident;
        // Fibonacci hashing of the inode number, whose low bits vary most.
        let mixed = (ino ^ dev.rotate_left(32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let shard = usize::try_from(mixed >> 57).unwrap_or(0) % DeepDirs::SHARDS;
        self.shards[shard]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Holds a handle of the directory `ident`, `depth` levels down.
    fn hold(&self, ident: DevIno, depth: u32) {
        let mut shard = self.shard(ident);
        if let hash_map::Entry::Vacant(first) = shard.first.entry(ident) {
            first.insert(depth);
        } else {
            shard.more.entry(ident).or_default().push(depth);
        }
    }

    /// Lets go of a handle of the directory `ident`, `depth` levels down,
    /// and of the directory with its last.
    fn release(&self, ident: DevIno, depth: u32) {
        let mut shard = self.shard(ident);
        let shard = &mut *shard;
        let hash_map::Entry::Occupied(mut more) = shard.more.entry(ident) else {
            shard.first.remove(&ident);
            return;
        };
        let depths = more.get_mut();
        if let Some(at) = depths.iter().position(|&other| other == depth) {
            depths.swap_remove(at);
        } else if let (Some(other), Some(first)) = (depths.pop(), shard.first.get_mut(&ident)) {
            *first = other;
        }
        if depths.is_empty() {
            more.remove();
        }
    }

    /// Whether `found` is true of the depth of a handle the walk holds of
    /// the directory `ident`; asked under the shard's lock.
    fn any_depth(&self, ident: DevIno, mut found: impl FnMut(u32) -> bool) -> bool {
        let shard = self.shard(ident);
        let Some(&first) = shard.first.get(&ident) else {
            return false;
        };
        found(first)
            || shard
                .more
                .get(&ident)
                .is_some_and(|more| more.iter().any(|&depth| found(depth)))
    }

    /// The handles held of the directory `ident`.
    #[cfg(test)]
    fn handles(&self, ident: DevIno) -> usize {
        let shard = self.shard(ident);
        usize::from(shard.first.contains_key(&ident)) + shard.more.get(&ident).map_or(0, Vec::len)
    }

    /// The directories held, each once however many handles hold it.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| shard.lock().unwrap().first.len())
            .sum()
    }
}

/// Room for one name of up to `NAME_MAX` (255) bytes and its separator.
const NAME_ROOM: usize = 256;

/// Paths relative to the root of one directory's entries, for the globs
/// and ignore rules, in one buffer: the directory's own, built once, then
/// each entry's name after it in turn. No handle holds its path relative
/// to the root, which would cost the `n²` bytes a full path does.
struct Rel {
    buf: Vec<u8>,
    /// The length of the directory's own path.
    dir: usize,
}

impl Rel {
    fn of(dir: &DirHandle) -> Rel {
        let buf = dir.rel();
        Rel {
            dir: buf.len(),
            buf,
        }
    }

    /// The path relative to the root of the directory's entry `name`.
    fn child(&mut self, name: &NameRef) -> &[u8] {
        self.buf.truncate(self.dir);
        if self.dir > 0 {
            self.buf.push(b'/');
        }
        self.buf.extend_from_slice(name.as_bytes());
        &self.buf
    }
}

/// The path of a directory just listed, built only when something asks
/// for it (a mount met, a `CACHEDIR.TAG` read): where a followed link led,
/// or its parent's path joined with its name.
struct ChildPath<'a> {
    dir: &'a DirHandle,
    name: &'a NameRef,
    target: Option<&'a Path>,
    built: OnceCell<PathBuf>,
}

impl<'a> ChildPath<'a> {
    fn new(dir: &'a DirHandle, name: &'a NameRef, target: Option<&'a Path>) -> ChildPath<'a> {
        ChildPath {
            dir,
            name,
            target,
            built: OnceCell::new(),
        }
    }

    fn get(&self) -> &Path {
        if let Some(target) = self.target {
            return target;
        }
        self.built.get_or_init(|| {
            let mut path = self.dir.path();
            path.push(self.name.as_os_str());
            path
        })
    }
}

/// What a completed walk counted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalkSummary {
    /// Entries delivered, the root included.
    pub entries: u64,
    /// Directories among them.
    pub dirs: u64,
    /// Directories that could not be read.
    pub unreadable_dirs: u64,
    /// Entries listed but not read ([`ScanEvent::Error`]).
    pub entry_errors: u64,
    /// Entries and directories that disappeared between being listed and
    /// being read ([`ScanEvent::Vanished`]).
    pub vanished: u64,
    /// Files left out and directories not entered by the excludes, and the
    /// containers not entered under [`WalkOptions::skip_containers`].
    pub excluded: u64,
    /// Directories listed but not entered ([`ScanEvent::Skipped`]).
    pub skipped_dirs: u64,
    /// Volumes met ([`ScanEvent::Volume`]), the root's included.
    pub volumes: u64,
    /// Volumes met but not entered, for the `mounts_excluded` warning.
    pub mounts_excluded: u64,
    /// `--clones` met a filesystem without clone ids
    /// ([`Provider::clones_unavailable`]).
    pub clones_unavailable: bool,
    /// The worker threads the walk ran.
    pub threads: usize,
    /// Each worker's figures, by worker number, under
    /// [`Counters::Workers`]; empty otherwise.
    pub workers: Vec<WorkerCounts>,
    /// The workers' total time listing directories and reading entries'
    /// attributes, when [`WalkOptions::counters`] is on and the provider
    /// times them apart ([`Provider::times_listing`]).
    pub phases: Option<WalkPhases>,
}

/// Walks `root` with this platform's provider, or the fallback provider
/// under [`WalkOptions::fallback`], delivering every entry to `sink`.
/// [`walk_with`] walks with a given provider.
///
/// Before it reads the root it samples the system's `FSEvents` event id
/// (macOS), and every volume it enters carries its mark at that id
/// ([`VolumeInfo::fsevents`]): a change made after the sample has a larger
/// id, so a rescan replaying from it misses nothing the walk did not see.
///
/// # Errors
///
/// As [`walk_with`], and [`WalkError::NoProvider`] on a platform other
/// than Linux and macOS.
pub fn walk(
    root: &Path,
    opts: &WalkOptions,
    sink: impl FnMut(ScanEvent),
) -> Result<WalkSummary, WalkError> {
    let provider = provider(opts)?;
    let now = fsevents::current_event_id();
    walk_with(
        &*provider,
        root,
        opts,
        fsevents::marking(now, fsevents::mark, sink),
    )
}

/// The provider [`walk`] reads with: this platform's, or the fallback
/// provider under [`WalkOptions::fallback`]. A caller that reads part of a
/// tree some other way wraps it and walks with [`walk_with`], marking the
/// volumes itself ([`fsevents::mark`]).
///
/// # Errors
///
/// [`WalkError::NoProvider`] on a platform other than Linux and macOS.
pub fn provider(opts: &WalkOptions) -> Result<Box<dyn Provider>, WalkError> {
    let provider = if opts.fallback {
        platform::fallback()
    } else {
        platform::native()
    };
    provider.ok_or(WalkError::NoProvider)
}

/// Sets the process up for walking: raises the descriptor limit, grows the
/// descriptor table to hold the descriptors a walk keeps open, and on macOS
/// keeps dataless files from downloading. A walk with this platform's
/// provider does it itself; a program that starts a thread before its first
/// walk calls it first, while it has one thread, because Linux makes a
/// process with more than one wait for an RCU grace period to grow the
/// table.
pub fn prepare() {
    platform::setup();
}

/// Arms Ctrl-C for a walk whose [`WalkOptions::cancel`] is `flag`: until
/// the guard returned is dropped, SIGINT sets `flag`, so that a running
/// walk stops within a directory per worker and returns
/// [`WalkError::Cancelled`], and calls `action`, which a program that ends
/// at once on Ctrl-C makes exit.
///
/// The process has one watcher thread for this, started by the first walk
/// armed, which takes each Ctrl-C to the walks armed when it came, every
/// one of them, and to none armed later or stood down before; one that
/// comes while the call arming the process's first walk installs the
/// handler reaches that walk. A Ctrl-C while no walk is armed sets the flag
/// of the walk stood down last, which the save after its walk may read, and
/// calls nothing. Arming and standing down never wait on the watcher or on
/// another walk's arm, and leave no thread behind. `action` is called on
/// the watcher, or on the thread that arms or stands down a walk once the
/// Ctrl-C came, under a lock every arm and stand-down takes, so that
/// dropping a guard waits for an action begun: it must not arm or stand
/// down a walk itself.
///
/// Returns `None`, arming nothing, when the process inherited SIGINT
/// ignored (a background job), Ctrl-C not being meant for it, or when the
/// watcher cannot be started; SIGINT then keeps its usual effect. A
/// process that arms its walks so does not also call
/// [`cancel_on_interrupt`].
pub fn watch_interrupt(flag: &Arc<AtomicBool>, action: fn()) -> io::Result<Option<InterruptWatch>> {
    platform::watch_interrupt(flag, action)
}

/// The signal that asks a process to end, which a save armed through
/// [`watch_save`] takes: Ctrl-C's `SIGINT`, `SIGTERM` (a service manager's
/// or `kill`'s stop) and `SIGHUP` (the terminal or the session gone).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Interrupt,
    Terminate,
    HangUp,
}

/// Arms a save whose stop flag is `flag` (the index writer's): until the
/// guard stands down ([`SaveWatch::stand_down`], or its drop), `SIGINT`,
/// `SIGTERM` and `SIGHUP` each set `flag`, so that the save stops and
/// removes what it wrote, and the guard keeps the first that came, which
/// its stand-down returns for the program to end by ([`end_by`]).
///
/// The signals reach the process's one watcher, as a Ctrl-C reaches it for
/// [`watch_interrupt`]: a save is armed beside the walks, through the same
/// handler, pipe and thread, never through [`cancel_on_interrupt`]'s
/// waiter, and starts them where no walk did. Each signal sets the flags of
/// the saves armed when it came and of the walks armed then; `SIGINT` also
/// calls the walks' actions, as it always has, `SIGTERM` and `SIGHUP`
/// none. `SIGTERM` and `SIGHUP` get their handler only while a save is
/// armed and their earlier actions back once the last stands down: a
/// program with handlers of its own for them, such as a terminal viewer,
/// keeps them, as long as it arms no save. A signal that comes after the
/// last save's own look, or a `SIGINT` while nothing is armed and no walk
/// has stood down, once a save has been armed, ends the process as its
/// default action would. A signal inherited ignored stays ignored.
///
/// Returns `None`, arming nothing, when the watcher cannot be started.
pub fn watch_save(flag: &Arc<AtomicBool>) -> io::Result<Option<SaveWatch>> {
    platform::watch_save(flag)
}

/// Ends the process by `ending`'s signal: its default action put back, on
/// this path alone, and the signal raised again, so that the process ends
/// as that signal ends it by default and its parent reads the status it
/// would have (a shell's 130, 143 or 129).
pub fn end_by(ending: Ending) -> ! {
    platform::end_by(ending)
}

/// Makes SIGINT set `flag`, the [`WalkOptions::cancel`] of the walks it is
/// given to: a running walk then stops within a directory per worker and
/// returns [`WalkError::Cancelled`]. A later call replaces the flag. For a
/// program with a thread of its own waiting for the Ctrl-C
/// ([`wait_for_interrupt`]), one walk at a time: each call empties the
/// wake-up pipe of Ctrl-Cs no thread waited for, and each stand-down wakes
/// one waiting thread, whichever. A program that arms walk after walk uses
/// [`watch_interrupt`] instead. Returns `false`, installing nothing, when
/// the process inherited SIGINT ignored (a background job): Ctrl-C was not
/// meant for it.
pub fn cancel_on_interrupt(flag: &Arc<AtomicBool>) -> io::Result<bool> {
    platform::cancel_on_interrupt(flag)
}

/// Blocks the calling thread until SIGINT arrives (`true`), or until
/// [`stand_down_interrupt`] is called or no handler was installed
/// (`false`). A thread that ends the process when a walk does not stop in
/// time waits here instead of polling the flag. A wake-up another thread
/// takes first leaves this one waiting for the next.
#[must_use]
pub fn wait_for_interrupt() -> bool {
    platform::wait_for_interrupt()
}

/// Wakes a thread waiting in [`wait_for_interrupt`], which returns
/// `false`, once the walk it watched is over. The handler stays installed:
/// a later SIGINT sets the flag, which no walk reads any more.
pub fn stand_down_interrupt() {
    platform::stand_down_interrupt();
}

/// Gives SIGINT back the action [`cancel_on_interrupt`] replaced, for a
/// program that installed the handler and cannot start the thread that
/// waits for it: Ctrl-C then has its usual effect again, and the flag is
/// no longer set. Nothing happens when no handler is installed.
pub fn restore_interrupt() -> io::Result<()> {
    platform::restore_interrupt()
}

/// The columns and rows of the terminal on stdout (`TIOCGWINSZ`); `None`
/// when stdout is not a terminal. The static treemap sizes itself by it.
pub fn terminal_size() -> Option<(u16, u16)> {
    platform::terminal_size()
}

/// Discards what the terminal open on `fd` has received and no process has
/// read, a line not ended yet among it: what a person typed, or pasted,
/// before a question was asked is no answer to it.
///
/// # Errors
///
/// The system's: `fd` is no terminal (`ENOTTY`), above all.
pub fn discard_terminal_input(fd: std::os::fd::BorrowedFd<'_>) -> io::Result<()> {
    platform::discard_terminal_input(fd)
}

/// Whether the terminal open on `fd` has a line to read, or gets one within
/// `wait`, which it then returns without waiting out. A line not ended yet
/// is not seen: a terminal that gives lines tells of no other input.
///
/// # Errors
///
/// The system's.
pub fn terminal_line_within(
    fd: std::os::fd::BorrowedFd<'_>,
    wait: std::time::Duration,
) -> io::Result<bool> {
    platform::terminal_line_within(fd, wait)
}

/// The operating system and its kernel release (`uname`: `Linux 6.8.0`,
/// `Darwin 25.6.0`), which an index records as `platform`.
pub fn system() -> String {
    platform::system()
}

/// The effective user id, which an index records as `scanning_uid`.
pub fn effective_uid() -> u32 {
    platform::effective_uid()
}

/// Whether the directory at `dir` holds a valid `CACHEDIR.TAG`: a regular
/// file whose first 43 bytes are the signature (`explain` asks of a path,
/// as the walk asks of each directory under `--exclude-caches`).
pub fn cachedir_tag(dir: &Path) -> bool {
    platform::cachedir_tag(dir)
}

/// The regular file at `path`, read whole: refused with
/// [`io::ErrorKind::FileTooLarge`] when it holds more than `cap` bytes
/// (never truncated), [`io::ErrorKind::IsADirectory`] for a directory and
/// [`io::ErrorKind::InvalidInput`] for anything else that is not a regular
/// file, so a FIFO cannot block the read and a device cannot fill memory.
/// Without `follow`, a final symbolic link is not followed and reads as
/// absent ([`io::ErrorKind::NotFound`]), as git reads an in-tree
/// `.gitignore` since 2.32.
///
/// Its callers: `explain`, for git's files, and the binary, for the files a
/// scan's options name (`--exclude-from`, `--ignore-from`, `[caches]
/// extra`), which a rescan takes from a saved scan. The scanner reads no
/// file's contents: the repository's invariant lists each exception, and
/// `explain`'s reads are one.
pub fn read_regular(path: &Path, cap: u64, follow: bool) -> io::Result<Vec<u8>> {
    platform::read_regular(path, cap, follow)
}

/// The bytes of `file` that hold data, from its start, counted until they
/// reach `enough` or the file ends (`lseek`'s `SEEK_DATA` and `SEEK_HOLE`,
/// which read no contents): a sparse file's holes count none. Where the
/// filesystem maps no holes, Linux reports the whole file, as an `NFSv3`
/// client does, and macOS fails; APFS reports no data at all for a file it
/// has compressed. `OpenZFS`, asked of a file whose writes have not synced,
/// waits for them or reports the whole file. A saved scan's reader asks it
/// of an index file whose blocks on disk hold fewer pages than its header
/// claims, which a filesystem that counts blocks late (`OpenZFS`, for
/// seconds after a write) or compresses reports as a sparse file does; an
/// error, or no data at all, tells it nothing.
pub fn data_bytes(file: &std::fs::File, enough: u64) -> io::Result<u64> {
    platform::data_bytes(file, enough)
}

/// Opens the regular file at `path` to read, without ever waiting: a FIFO,
/// a device, a symbolic link or a directory at the path is refused, the
/// first three unopened, and the file is checked again through the
/// descriptor, so nothing swapped in after the first check is returned. A
/// saved scan's reader opens its file with it, once, before `SQLite` does.
pub fn open_regular(path: &Path) -> io::Result<std::fs::File> {
    platform::open_regular(path)
}

/// Opens the directory at `path` to read, and nothing else
/// (`O_DIRECTORY | O_NOFOLLOW`), without ever waiting: a FIFO, a device, a
/// symbolic link or a file at the path fails the open, which never opens it.
/// A spill opens the index directory's `out` with it to set its mode.
///
/// # Errors
///
/// The open's error.
pub fn open_directory(path: &Path) -> io::Result<std::fs::File> {
    platform::open_directory(path)
}

/// A name that opens `file` itself, whatever its path names now, where the
/// platform names descriptors in a way `SQLite` opens as it is:
/// `/dev/fd/N` on macOS. `Ok(None)` where it names none `SQLite` can open
/// (Linux, where `SQLite` resolves `/dev/fd/N` back to the file's path):
/// the caller hands `SQLite` the path. An error where the platform names
/// descriptors and this one's name fails, or reports another file: the
/// caller refuses the file rather than open its path. On macOS a lookup of
/// the name can fail for a moment while another process looks up its own
/// descriptor of the same number, as `SQLite`'s own lookup of it can: the
/// name is asked of the system until it answers, 64 times at most.
///
/// # Errors
///
/// The name's lookup failed 64 times, or it reports another file than
/// `file` (its type or its inode).
pub fn descriptor_path(file: &std::fs::File) -> io::Result<Option<std::path::PathBuf>> {
    platform::descriptor_path(file)
}

/// The most memory this process has held resident at once, in bytes, as
/// the system counts it (`getrusage`); `None` where it cannot tell. A test
/// measures what code takes with it, from outside the code: in a process
/// of its own, since the peak is the whole process's and never falls.
#[must_use]
pub fn peak_resident() -> Option<u64> {
    platform::peak_resident()
}

/// The file at `path` opened to be written, neither made nor emptied, and
/// without waiting: a FIFO nobody reads fails at once ([`nobody_reads`])
/// where an open that may wait would wait for a reader, so what the open
/// reached can be checked through its descriptor before anything waits on
/// it. Write through it with [`write_waiting`]. The binary's `-o FILE`.
pub fn open_to_write_no_wait(path: &Path) -> io::Result<std::fs::File> {
    platform::open_to_write_no_wait(path)
}

/// Whether `e`, a failure of [`open_to_write_no_wait`], is the one a FIFO
/// nobody reads gives (`ENXIO`; a socket gives it too on Linux).
pub fn nobody_reads(e: &io::Error) -> bool {
    platform::nobody_reads(e)
}

/// Whether the character device numbered `rdev` is a raw disk, one whose
/// writes reach a disk or its flash as they come: macOS's `/dev/rdiskN`, the
/// same disk as the block device `/dev/diskN`; on Linux, the raw driver's
/// `/dev/raw/rawN` (kernels before 5.14), SCSI generic `/dev/sgN`, whose
/// write is a command to the device, and MTD's `/dev/mtdN`. None on another
/// system, where no rule is built. Fails only where `/dev` cannot be listed,
/// on macOS.
pub fn raw_disk(rdev: u64) -> io::Result<bool> {
    platform::raw_disk(rdev)
}

/// Writes `buf` through `file`, opened by [`open_to_write_no_wait`], as an
/// open that may wait would: a write that would wait for room (a FIFO's
/// slow reader) waits for it, and no flag of the open is changed.
pub fn write_waiting(file: &std::fs::File, buf: &[u8]) -> io::Result<usize> {
    platform::write_waiting(file, buf)
}

/// Whether the process with id `pid` is running (`scans --prune` keeps the
/// temporary file of a write still in progress).
pub fn process_alive(pid: u32) -> bool {
    platform::process_alive(pid)
}

/// The command lines that show `path` in the desktop's file manager, the
/// entry selected in the folder that holds it where the file manager can,
/// never opened with its default handler: each a program and its
/// arguments, to be tried in order, one that cannot start or exits with a
/// failure giving way to the next. On macOS, Finder's reveal (`open -R`);
/// elsewhere the freedesktop file manager interface's `ShowItems` through
/// `dbus-send`, alone: nothing opens the entry or its folder where no file
/// manager answers. None for a path that is not absolute, which a command
/// line could read as an option.
#[must_use]
pub fn reveal_commands(path: &Path) -> Vec<Vec<OsString>> {
    platform::reveal_commands(path)
}

/// The user's cache directory under `home` when `XDG_CACHE_HOME` is unset:
/// `~/Library/Caches` on macOS, `~/.cache` elsewhere.
pub fn cache_dir(home: &Path) -> PathBuf {
    platform::cache_dir(home)
}

/// Moves `path` itself (a link, not what it leads to) to the Trash, as
/// `clean` does, only when its device and inode are still `expect`, the
/// plan's.
///
/// - **macOS.** Through `NSFileManager`'s `trashItemAtURL`, into the
///   volume's Trash. The call takes a path, so the item's directory is
///   opened as below and held, and named to the call by its id
///   (`/.vol/<device>/<inode>`), so that a directory on its path swapped for
///   a symbolic link since leads it nowhere else (`docs/limits.md` names the
///   moments left). What was moved is checked: when it cannot be shown to be
///   `expect`, it stays in the Trash and the move fails. An item whose path
///   is too long for the system to look it up by that name stays. A
///   volume that cannot name a directory by its id (FAT32, exFAT, UDF) keeps
///   its items, and so does an item a file provider keeps, which that name
///   would take out of the provider's folder: one the system gives the
///   provider's own Trash (iCloud's), or none on the home's volume, as it
///   gives none for a provider's own folder (`~/Desktop` in iCloud). So does
///   one it could not be told apart from such an item where the account's
///   home cannot be found, is a symbolic link, or holds no `.Trash`
///   ([`TrashError::ByPathOnly`]).
/// - **Linux.** By the XDG Trash specification, renamed into the home Trash
///   for an item on its filesystem and the volume's own (`.Trash/$uid` or
///   `.Trash-$uid`) otherwise, never copied, and through descriptors, as
///   [`unlink_checked`] deletes: its directory opened from `/` one
///   component at a time without following a link, the entry read through
///   that directory's descriptor, the Trash chosen by that directory's
///   device, and the entry renamed into the Trash's `files` directory,
///   itself opened without following a link, with `renameat2`'s
///   `RENAME_NOREPLACE`. What was moved is read again in the Trash and
///   moved back when it is not `expect` or cannot be read.
///
/// Nothing is ever removed.
///
/// # Errors
///
/// [`TrashError::Changed`] when the item, or a directory on the way to it,
/// is not what the plan saw; [`TrashError::Unavailable`] where the item's
/// volume has no Trash the move can use; [`TrashError::ByPathOnly`] where
/// macOS could move it only by its path, or only out of its provider's folder;
/// [`TrashError::Failed`] when the item cannot be read or moved, or what was
/// moved cannot be shown to be it.
pub fn move_to_trash(path: &Path, expect: (u64, u64)) -> Result<(), TrashError> {
    platform::trash(path, expect)
}

/// Deletes `name`, any entry but a directory (a symbolic link itself, never
/// what it leads to), from `parent`, as `clean --permanent` does: only when
/// its device and inode, read through `parent`'s descriptor without
/// following a link, are `expect`. Adds to `freed` its bytes on disk when
/// this was its last link.
///
/// # Errors
///
/// [`RemoveError::Changed`] when the entry is gone, is another device and
/// inode, or is a directory; [`RemoveError::Io`] when it cannot be removed.
pub fn unlink_checked(
    parent: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
    freed: &mut u64,
) -> Result<(), RemoveError> {
    platform::unlink_checked(parent, name, expect, freed)
}

/// Creates the file `name` in `parent` to read and write it, mode 0600 before
/// the umask: through `parent`'s descriptor, so a directory swapped for a
/// symbolic link since `parent` was opened is never reached, and only where
/// nothing is at the name, not even a symbolic link (`O_CREAT | O_EXCL`), so
/// the file is new and this caller's alone. A spilled envelope is written so,
/// into the index directory's `out`, and a scan being saved, into its `scans`.
///
/// # Errors
///
/// [`io::ErrorKind::AlreadyExists`] when something is at the name;
/// [`io::ErrorKind::InvalidInput`] when `name` is not one name in the
/// directory; otherwise the open's error.
pub fn create_checked(parent: &CheckedDir, name: &OsStr) -> io::Result<std::fs::File> {
    platform::create_checked(parent, name)
}

/// Syncs the directory `dir` to the disk, so that a name made, renamed or
/// removed in it lasts: through `dir`'s descriptor, so whatever was put at its
/// path since it was opened is never opened, a FIFO that would hold the open
/// included. A saved scan's rename into the index directory's `scans` is made
/// durable so.
///
/// # Errors
///
/// The directory's read permission is needed, as it is opened again to be
/// synced; otherwise the sync's error.
pub fn sync_checked(dir: &CheckedDir) -> io::Result<()> {
    platform::sync_checked(dir)
}

/// Renames `from` to `to`, both names in `dir`, only where nothing is at
/// `to`, through `dir`'s descriptor: the system's rename that refuses a
/// name taken (`renameat2`'s `RENAME_NOREPLACE` on Linux, `renameatx_np`'s
/// `RENAME_EXCL` on macOS). Nothing at `to` is ever replaced. A saved scan
/// is put at its name so.
///
/// # Errors
///
/// [`io::ErrorKind::AlreadyExists`] when something is at `to`;
/// [`io::ErrorKind::Unsupported`], nothing renamed, where the filesystem or
/// the kernel has no such rename (NFS, 9p and some FUSE and overlay setups
/// on Linux; some filesystems on macOS): [`link_no_replace`] then does what
/// it can; [`io::ErrorKind::InvalidInput`] when a name is not one name in
/// the directory; otherwise the rename's error.
pub fn rename_no_replace(dir: &CheckedDir, from: &OsStr, to: &OsStr) -> io::Result<()> {
    platform::rename_no_replace(dir, from, to)
}

/// Gives the file `from` in `dir` the name `to` there too, only where
/// nothing is at `to` (`linkat`, through `dir`'s descriptor, never
/// following a link at `from`): where [`rename_no_replace`] is unsupported,
/// a save gives its file its name so, then removes the temporary name.
///
/// # Errors
///
/// [`io::ErrorKind::AlreadyExists`] when something is at `to`;
/// [`io::ErrorKind::InvalidInput`] when a name is not one name in the
/// directory; otherwise the link's error, where the filesystem has no hard
/// links among them.
pub fn link_no_replace(dir: &CheckedDir, from: &OsStr, to: &OsStr) -> io::Result<()> {
    platform::link_no_replace(dir, from, to)
}

/// Gives what is at `path` the mode 0700, the owner's alone, by its name
/// and never through a symbolic link at its last component (`fchmodat`
/// with `AT_SYMLINK_NOFOLLOW`): no permission on the directory itself is
/// needed, so a directory a save made under a umask that clears its
/// owner's read bit is given its mode too.
///
/// # Errors
///
/// [`io::ErrorKind::Unsupported`], nothing changed, where the C library
/// cannot set a mode so (an old glibc, or glibc without `/proc`) or a
/// symbolic link is at `path` on Linux; [`io::ErrorKind::NotFound`] from
/// musl without `/proc` as from a path with nothing at it;
/// [`io::ErrorKind::PermissionDenied`] from a sandbox that refuses the
/// system call glibc 2.39 makes (`fchmodat2`) as from another user's
/// directory; otherwise the system's error.
pub fn make_private(path: &Path) -> io::Result<()> {
    platform::make_private(path)
}

/// Syncs `file`'s data to the disk: on macOS to the disk's medium
/// (`F_FULLFSYNC`), with `fsync` where the filesystem has no such sync, as
/// `SQLite` falls back (an SMB share, a FUSE filesystem); `fsync` on Linux.
/// [`sync_checked`] syncs a directory the same way.
///
/// # Errors
///
/// The sync's error.
pub fn sync_file(file: &std::fs::File) -> io::Result<()> {
    platform::sync_file(file)
}

/// Deletes the directory `name` and everything under it from `parent`, as
/// `clean --permanent` does: only when its device and inode are `expect`;
/// then depth first through each directory's descriptor, each opened with
/// `O_NOFOLLOW | O_DIRECTORY` and checked to be the directory just read,
/// never into a directory of another device or a mount point (nor one
/// whose mount nothing can tell), removed bottom up with `AT_REMOVEDIR`.
/// Adds to `freed`, as it goes, the bytes on disk of each inode whose last
/// link it removed and of each directory.
///
/// # Errors
///
/// [`RemoveError::Changed`] when the directory, or one under it, is gone or
/// is not what was just read of it; [`RemoveError::Mount`] for a mount
/// point or another device's directory under it, [`RemoveError::Subvolume`]
/// for another device's directory that the system says is no mount's root
/// (on Linux a btrfs subvolume), and [`RemoveError::MountUnknown`] for a
/// directory whose mount nothing can tell, any of which stays with every
/// directory above it;
/// [`RemoveError::Io`] when an entry cannot be read or removed. What was
/// removed before the failure stays removed.
pub fn remove_dir_checked(
    parent: &CheckedDir,
    name: &OsStr,
    expect: (u64, u64),
    freed: &mut u64,
) -> Result<(), RemoveError> {
    platform::remove_dir_checked(parent, name, expect, freed)
}

/// The process's soft descriptor limit, raised first as a walk raises it
/// (to the hard limit or 65,536, or macOS's 10,240 where that is refused);
/// `None` where it cannot be read. A walk keeps up to half of it (at most
/// 1,024): a caller keeping descriptors of its own beside a walk sizes its
/// share by the rest.
pub fn descriptor_limit() -> Option<usize> {
    platform::descriptor_limit()
}

/// Whether `path` itself is a macOS firmlink, by the system's table of them
/// (`/usr/share/firmlinks`): `clean` refuses one. Never elsewhere.
pub fn is_firmlink(path: &Path) -> bool {
    platform::firmlink(path)
}

/// Whether the entry at `path`, absolute and resolved, read as `meta`
/// without following a link, is a mount point: `clean` refuses one
/// (`mount_point`). `/`, which has no directory, is never one here; the
/// caller judges it.
///
/// - **Linux.** A directory on another device than its parent is one (a
///   mount, or a btrfs subvolume, which `--permanent` never enters either).
///   Otherwise an entry is one when it is the root of a mount, or an
///   automount point, read through its directory's descriptor: `statx`'s
///   mount-root attribute (Linux 5.8); else its mount id against its
///   directory's, from `name_to_handle_at`; else the mount table
///   (`/proc/self/mountinfo`); and where none of them answers, when its
///   device is not its directory's. A file's device alone says nothing:
///   overlayfs reports a directory on the overlay's device and a file on
///   the device of the layer under it (without `xino`), so a file of a
///   merged directory is no mount point, and a file bind mount is one.
/// - **macOS.** When its device is not its directory's: every mount has a
///   device of its own, and there are no bind mounts.
pub fn is_mount_point(path: &Path, meta: &std::fs::Metadata) -> bool {
    platform::mount_point(path, meta)
}

/// Whether the volume holding `path` is mounted read-only (`statvfs`'s
/// `ST_RDONLY`): `clean` refuses an item on one.
pub fn read_only_volume(path: &Path) -> io::Result<bool> {
    platform::read_only(path)
}

/// A directory's modification and status-change times, in Unix
/// nanoseconds, as [`stamp_dirs`] reads them and the walk records them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirStamp {
    /// The last change to its entries: a name added, removed or renamed.
    pub mtime_ns: i64,
    /// The last change to the directory itself: those, and its mode, owner
    /// or links.
    pub ctime_ns: i64,
}

impl DirStamp {
    /// The later of the two times, which `scans --check` compares with the
    /// saved scan's for exact equality.
    pub fn latest_ns(&self) -> i64 {
        self.mtime_ns.max(self.ctime_ns)
    }
}

/// The stamp of each directory at `dirs`, in their order: one call per path
/// asking for the type and the two times alone (`statx` on Linux,
/// `getattrlist` on macOS), with the walk's flags, so a directory nothing
/// has touched since a walk reads as the walk recorded it. A final symlink
/// is not followed, unless `follow_symlinks` says the walk followed links
/// ([`WalkOptions::follow_symlinks`]): that walk records a link to a
/// directory as the directory, under the link's name, and the pieces of a
/// long path are then opened through links too. A path that is no longer a
/// directory (a file, a link not followed) is `ENOTDIR`; one gone,
/// `ENOENT`. A path longer than `PATH_MAX` is read relative to its leading
/// directories, opened a piece at a time.
pub fn stamp_dirs<'a>(
    dirs: impl Iterator<Item = &'a Path>,
    follow_symlinks: bool,
) -> Vec<io::Result<DirStamp>> {
    platform::stamp_dirs(dirs, follow_symlinks)
}

/// Whether this process lacks macOS's Full Disk Access, by the heuristic
/// probe of `home`'s privacy-protected folders (`~/Library/Mail` and
/// `~/Library/Safari`): opening both fails with `EPERM`, the refusal of
/// macOS's privacy protections (TCC), where a missing folder fails with
/// `ENOENT` and an unreadable one with `EACCES`. Never on Linux, which has
/// no such protection. A debug build under `DUSCOPE_TEST_TCC=denied` answers
/// as TCC would refuse both, on every platform, for the tests.
pub fn full_disk_access_missing(home: &Path) -> bool {
    platform::full_disk_access_missing(home)
}

/// Whether a walk of `root` under `opts` reaches `path`, both absolute and
/// resolved, by their paths: `path` is `root` or lies below it, by any path
/// the system gives it. On macOS a directory of the Data volume has two,
/// one through the firmlinks (`/Users/a`) and one under the volume's own
/// mount point (`/System/Volumes/Data/Users/a`); resolving a path keeps the
/// one given, and the walk reaches the directory by either, as its rule for
/// the Data volume enters one or the other: the firmlink, from a root that
/// holds it, and the path under the mount point from a root that holds that
/// path, where the walk enters the mount point (`-x` keeps it out, but for
/// a root that holds every firmlink). Elsewhere a directory has one.
pub fn reaches(root: &Path, path: &Path, opts: &WalkOptions) -> bool {
    platform::reaches(root, path, opts)
}

/// Whether a walk rooted at `folder`, a directory below `root`, both
/// absolute and resolved, would go differently under `folder` than a walk
/// of `root` goes there by the rule for macOS's Data volume, which rests on
/// where the walk starts. A directory a firmlink leads to has two ways in,
/// the firmlink and its path under the Data volume's mount point
/// (`/System/Volumes/Data`), and the root decides which one a walk takes, as
/// it decides whether `-x` enters the mount point: `/System` differs from
/// `/`, and `/System/Library` from `/System`. Elsewhere there is no such
/// rule, and the answer is false.
///
/// It is not the only thing that rests on where a walk starts, and it reads
/// only the system's firmlink table: a bind mount of a folder already on
/// the walk's path is a cycle the walk does not enter
/// ([`Skip::BindCycle`]), and a walk that starts below that folder has not
/// met it, so it enters the mount and reads the tree it leads to (Linux's
/// `/mnt/x` bound to `/` is all of `/` again to a walk of `/mnt`). Whether
/// such a mount lies below `folder` is the saved scan's to say, by the
/// volumes it did not enter.
pub fn walk_differs_below(root: &Path, folder: &Path, opts: &WalkOptions) -> bool {
    platform::walk_differs_below(root, folder, opts)
}

/// The app a Full Disk Access grant for this process belongs to: on macOS
/// the app bundle the nearest such ancestor process runs from, named by its
/// outermost bundle (`Terminal`, `iTerm`, `Visual Studio Code`, `Claude`),
/// since the privacy protections hold a command to the grant of the app
/// that started it. `None` when no ancestor runs from an app bundle, and
/// on other platforms.
pub fn host_app() -> Option<String> {
    platform::host_app()
}

/// The extents of the regular file at `path`, and of those the bytes the
/// filesystem shares with another file or a snapshot, as `explain --clones`
/// reads them on demand: btrfs and XFS reflinks through Linux's `FIEMAP`,
/// with read access only (the file is opened read-only and never read).
/// `Ok(None)` where the platform keeps no such map, as macOS, whose clone
/// ids the scan reads instead; an error where the path cannot be resolved
/// without following a symbolic link in any of its components, or does not
/// name a regular file, which is then never opened for reading; and an
/// [`io::ErrorKind::Unsupported`] one, with nothing opened, where its
/// filesystem keeps no extent map that is read (tmpfs, exFAT, ZFS, an
/// overlay, a network or FUSE filesystem).
pub fn extents(path: &Path) -> io::Result<Option<Extents>> {
    platform::extents(path)
}

/// The result queue holds this many directory batches per worker, as in
/// dua-core; a worker blocks on a full queue until the sink catches up.
const QUEUED_BATCHES_PER_WORKER: usize = 2;

/// How long the sink's thread waits for a batch before it checks the
/// cancellation flag and the workers again.
const POLL: Duration = Duration::from_millis(50);

/// Reported for a directory whose read failed without an OS error number.
/// `EIO` is 5 on Linux and macOS alike.
pub(crate) const EIO: i32 = 5;

/// What a failed read means, by its error number: the error matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failed {
    /// `EACCES`, `EPERM` and the rest: the directory is listed empty, with
    /// the error number.
    Unreadable,
    /// `ENOENT`, `ESTALE`, and `ENOTDIR` for a directory replaced by a file:
    /// it disappeared, as listed, after it was listed.
    Vanished,
    /// `ELOOP`, `ENAMETOOLONG`, `EIO`: an error of the entry, recorded on
    /// the directory that listed it with the entry dropped, for a link
    /// followed under `--follow-symlinks`. A directory that fails this way
    /// when it is read has had its entry delivered already, so it is listed
    /// empty with the error number, as an unreadable one.
    OnParent,
}

impl Failed {
    fn of(errno: i32) -> Failed {
        match errno {
            libc::ENOENT | libc::ESTALE | libc::ENOTDIR => Failed::Vanished,
            libc::ELOOP | libc::ENAMETOOLONG | libc::EIO => Failed::OnParent,
            _ => Failed::Unreadable,
        }
    }
}

/// The names one [`Job::Stat`] reads: the Linux floor's batch size, which
/// spreads a wide directory's per-entry calls over every worker.
pub(crate) const STAT_BATCH: usize = 1024;

/// How many entries a streaming read holds before it flushes them to the
/// walk ([`Provider::read_dir_streaming`]).
pub const STREAM_CHUNK: usize = 4096;

/// What [`Provider::read_dir_streaming`] calls with the entries, errors and
/// names left for later read so far; it takes the entries and errors, and
/// the names in whole stat batches.
pub type Flush<'a> = dyn FnMut(&mut Vec<Entry>, &mut Vec<ScanError>, &mut Vec<NameRef>) + 'a;

/// Cuts the names a directory's read left for later into [`Job::Stat`]
/// batches of at most [`STAT_BATCH`], each in a Vec of its own size.
/// Splitting one Vec repeatedly would leave every batch holding the capacity
/// of all the names after it: a million names would hold about 8 GB.
fn stat_batches(later: Vec<NameRef>) -> impl Iterator<Item = Vec<NameRef>> {
    let mut names = later.into_iter();
    std::iter::from_fn(move || {
        let batch: Vec<NameRef> = names.by_ref().take(STAT_BATCH).collect();
        (!batch.is_empty()).then_some(batch)
    })
}

/// A job for the pool.
enum Job {
    /// Read one directory.
    ReadDir(Arc<DirHandle>),
    /// Read a batch of names a directory's read left for later.
    Stat(Arc<Split>, Vec<NameRef>),
}

/// A directory whose read left names for [`Job::Stat`]s.
struct Split {
    dir: Arc<DirHandle>,
    /// Every name the directory listed, for the cache rules' markers.
    listing: Option<Arc<HashSet<NameRef>>>,
    /// The directory's read plus its stat jobs not yet done; the part that
    /// takes it to 0 closes the directory.
    parts: AtomicUsize,
    /// The error the directory's read ended with after it had flushed, for
    /// the closing part; 0 for none.
    errno: AtomicI32,
    /// Whether the directory vanished during its read, for the closing part.
    vanished: AtomicBool,
}

/// What workers send to the sink's thread.
enum Event {
    /// Entries and errors of one directory, which may also close it.
    Batch(Batch),
    /// Every directory has been read.
    Finished,
}

struct Batch {
    dir: DirId,
    entries: Vec<Entry>,
    errors: Vec<ScanError>,
    /// Entries of `dir` that disappeared after they were listed.
    vanished: Vec<NameRef>,
    /// Whether `dir` itself disappeared after it was listed; only on a
    /// closing batch.
    dir_vanished: bool,
    /// Entries left out or not entered by the excludes.
    excluded: u64,
    /// Volumes first met among `entries`.
    volumes: Vec<VolumeInfo>,
    /// Directories among `entries` the walk does not enter, why, and
    /// whether each is an automount point not yet triggered.
    skipped: Vec<(DirId, Skip, bool)>,
    /// Whether this is the directory's last batch.
    closes: bool,
    /// Why the directory could not be read; only on a closing batch.
    errno: Option<i32>,
}

/// The state the workers share, beside the pool's own.
struct Walk<'a, P: ?Sized> {
    provider: &'a P,
    opts: &'a WalkOptions,
    /// Jobs queued or running; the worker that takes it to 0 sends
    /// [`Event::Finished`] (upstream's `Root::pending`).
    pending: AtomicUsize,
    /// The next directory id; the root has 0.
    next_dir: AtomicU32,
    /// Set when the ids ran out.
    out_of_ids: AtomicBool,
    /// The deep directories the walk holds, for the test for a directory on
    /// a directory's path ([`DirHandle::on_path`]).
    deep: Arc<DeepDirs>,
    /// The root's mount id, which `-x` confines the walk to.
    root_mnt_id: u64,
    /// The mount id `-x` keeps the walk on beside the root's
    /// ([`Provider::joined_volume`]); `None` without `-x`.
    joined: Option<u64>,
    /// The mounts met so far but the root's: what each is, and whether its
    /// volume has been reported.
    mounts: MetMounts,
    /// The root's mount, met and reported as the walk starts. The walk holds
    /// the root open to its end, so its id stays the root's.
    root_mount: Arc<Met>,
    /// What a checked walk's reads of volumes share, for this walk alone, and
    /// what says whether the mount table changed.
    mount_table: platform::WalkMounts,
    /// What the walk leaves out, when it leaves anything out.
    excludes: Option<Excludes<'a>>,
    /// The identities, `(dev, ino)`, of the containers the walk lists
    /// without entering ([`WalkOptions::skip_containers`]).
    containers: Vec<(u64, u64)>,
    /// The directories read through links, under `--follow-symlinks`.
    linked: Option<LinkedDirs>,
    /// The folders with more than one hard link, read through one link.
    hard_links: HardLinks,
    /// What the walk counts: [`WalkOptions::counters`], or nothing when it
    /// asks for listing times alone and the provider cannot tell them apart.
    counters: Counters,
    /// Each worker's figures, when it counts anything.
    slots: Option<Vec<CachePadded<Slot>>>,
}

/// The directories a walk under `--follow-symlinks` reads through links, by
/// device and inode, so that it reads each of them once however many links
/// lead to it, as GNU `du -L` counts each once: a link to one already read
/// stays a link, and below a followed link a directory already read through
/// another link is left out. One that the walk met through a link and did
/// not enter (an exclude, a mount it does not cross) is not kept here, so
/// another link can still read it. Nor are the tree's own directories: the
/// walk reads each where it lies, and a link into the tree reads what it
/// leads to once more. So every directory is read at most twice, and a tree
/// of links costs the walk no more than the directories it leads to, where
/// following each link would read a directory once per path to it: 2^n
/// times at the bottom of n levels of two links each.
///
/// The set is cut into shards by key, each behind its own lock, so the
/// workers rarely wait on each other: a directory reached through a link
/// takes one lock, at most twice.
struct LinkedDirs {
    shards: Box<[Mutex<HashSet<DevIno>>]>,
}

/// A directory's device and inode.
type DevIno = (u64, u64);

impl LinkedDirs {
    /// The shards: a power of two, several per worker at the most threads
    /// a walk runs by default (32).
    const SHARDS: usize = 128;

    fn new() -> LinkedDirs {
        LinkedDirs {
            shards: (0..LinkedDirs::SHARDS).map(|_| Mutex::default()).collect(),
        }
    }

    /// Whether the walk reads `dir` through a link already.
    fn reads(&self, dir: DevIno) -> bool {
        self.shard(dir).contains(&dir)
    }

    /// Records that the walk reads `dir` through a link: true for the one
    /// caller that is to read it.
    fn claim(&self, dir: DevIno) -> bool {
        self.shard(dir).insert(dir)
    }

    /// The shard that holds `(dev, ino)`, if the set does.
    fn shard(&self, (dev, ino): DevIno) -> std::sync::MutexGuard<'_, HashSet<DevIno>> {
        // Fibonacci hashing of the inode number, whose low bits vary most.
        let mixed = (ino ^ dev.rotate_left(32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let shard = usize::try_from(mixed >> 57).unwrap_or(0) % LinkedDirs::SHARDS;
        self.shards[shard]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// A directory a symbolic link led to, under `--follow-symlinks`.
struct Followed {
    /// Where the link led: the path the directory is read from.
    target: PathBuf,
    /// The link's own entry, as its directory lists it where the walk reads
    /// what it led to through another link.
    link: Entry,
}

/// The folders with more than one hard link (HFS+'s, which Time Machine
/// makes) whose links the walk has met. The walk reads such a folder through
/// one link, its first in the scan's order that the walk would enter, and
/// lists every other link without entering it ([`Skip::LaterLink`]). The
/// scan's order is pre-order with siblings by the bytes of their names, the
/// order the roll-up numbers entries in, through the tree where a link not
/// entered holds nothing.
///
/// The workers meet links in no fixed order, so a folder is decided only
/// when no link the walk has not met yet can come before the first it has.
/// Until then each link met waits, unread. When the walk has nothing else
/// to read, every link it has not met lies below a waiting one, which comes
/// before it: so the first waiting link is its folder's first, and so is
/// the first of each folder all of whose links wait (as many as its link
/// count). Those folders are decided, their first links read and their
/// others listed; a link of a decided folder met later is listed at once,
/// and the walk goes on until no link waits. Which link is read, which are
/// listed, and so every total, depend on the tree alone, whatever the
/// threads (with `--follow-symlinks`, on the paths that reached followed
/// directories too). A round decides one folder at least; a tree whose
/// linked folders have all their links inside it takes one round for each
/// level at which they nest, and a folder whose other links lie outside the
/// scan's root takes a round of its own. Without such folders none waits.
///
/// A round costs what it decides: the waiting links are kept in the scan's
/// order, and each folder's count of them as they come, so a round looks
/// up the first link and the folders made whole since the last round, and
/// touches no other.
struct HardLinks {
    state: Mutex<LinkState>,
}

#[derive(Default)]
struct LinkState {
    /// The folders decided, by device and inode.
    decided: HashSet<DevIno>,
    /// The links that wait, in the scan's order: each one's place (the
    /// names on its path below the root, each ended by a NUL, which sorts a
    /// directory before what it holds) and its folder.
    waiting: BTreeMap<Vec<u8>, DevIno>,
    /// The folders not yet decided whose links wait.
    folders: HashMap<DevIno, Folder>,
    /// The folders all of whose links wait, since the last round.
    whole: Vec<DevIno>,
}

/// A folder not yet decided, and its links that wait.
struct Folder {
    /// Its link count, the most its links' entries gave.
    links: u32,
    /// Its links met by their own names: not through a symbolic link
    /// followed, nor below one, which reach a link already counted, or a
    /// folder by a path that is none of its links.
    named: u32,
    /// Whether it is in [`LinkState::whole`].
    whole: bool,
    /// Its waiting links, each with its place in the scan's order.
    met: Vec<(Vec<u8>, DirHandle)>,
}

/// What a round decided: the links the walk reads, and those it lists.
#[derive(Default)]
struct Round {
    entered: Vec<DirHandle>,
    listed: Vec<DirId>,
}

impl HardLinks {
    fn new() -> HardLinks {
        HardLinks {
            state: Mutex::default(),
        }
    }

    /// Takes `handle`, the link `name` of `dir` to a folder with
    /// `entry.nlink` links that the walk would enter: `true` when its folder
    /// is decided already, and the link is listed; otherwise it waits.
    fn meet(&self, dir: &DirHandle, entry: &Entry, handle: DirHandle) -> bool {
        let ident = (entry.dev, entry.ino);
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *guard;
        if state.decided.contains(&ident) {
            return true;
        }
        let mut key = dir.rel();
        for byte in &mut key {
            if *byte == b'/' {
                *byte = 0;
            }
        }
        if !key.is_empty() {
            key.push(0);
        }
        key.extend_from_slice(entry.name.as_bytes());
        key.push(0);
        state.waiting.insert(key.clone(), ident);
        let folder = state.folders.entry(ident).or_insert_with(|| Folder {
            links: 0,
            named: 0,
            whole: false,
            met: Vec::new(),
        });
        folder.links = folder.links.max(entry.nlink);
        if !handle.linked {
            folder.named += 1;
        }
        folder.met.push((key, handle));
        if !folder.whole && folder.named >= folder.links {
            folder.whole = true;
            state.whole.push(ident);
        }
        false
    }

    /// Decides, once the walk has nothing else to read, the folders that no
    /// link it has not met can change: the first waiting link's, and each
    /// whose links all wait. `None` when no link waits.
    fn resolve(&self) -> Option<Round> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *guard;
        let (_, &first) = state.waiting.first_key_value()?;
        let mut decide = vec![first];
        for ident in std::mem::take(&mut state.whole) {
            // A link met since may have raised the folder's count.
            if let Some(folder) = state.folders.get_mut(&ident) {
                folder.whole = folder.named >= folder.links;
                if folder.whole && ident != first {
                    decide.push(ident);
                }
            }
        }
        #[cfg(test)]
        tests::RESOLVE_STEPS.with(|steps| steps.set(steps.get() + decide.len()));
        let mut round = Round::default();
        for ident in decide {
            let Some(folder) = state.folders.remove(&ident) else {
                continue;
            };
            state.decided.insert(ident);
            #[cfg(test)]
            tests::RESOLVE_STEPS.with(|steps| steps.set(steps.get() + folder.met.len()));
            let read = folder
                .met
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| a.0.cmp(&b.0))
                .map_or(0, |(i, _)| i);
            for (i, (key, handle)) in folder.met.into_iter().enumerate() {
                state.waiting.remove(&key);
                if i == read {
                    round.entered.push(handle);
                } else {
                    round.listed.push(handle.id());
                }
            }
        }
        Some(round)
    }
}

/// What adopting a directory's entries found beside them.
#[derive(Default)]
struct Adopted {
    /// Volumes first met.
    volumes: Vec<VolumeInfo>,
    /// Directories listed but not entered, why, and whether each is an
    /// automount point not yet triggered.
    skipped: Vec<(DirId, Skip, bool)>,
    /// Names that vanished after they were listed.
    vanished: Vec<NameRef>,
    /// Entries left out or not entered by the excludes.
    excluded: u64,
}

/// A mount the walk has met.
#[derive(Debug)]
struct Met {
    /// What [`Provider::mount_info`] said; `None` when it could not be read,
    /// and for the root's mount, which the walk is on whatever it is.
    info: Option<VolumeInfo>,
    /// Whether its volume has been reported.
    reported: AtomicBool,
}

impl Met {
    fn new(info: Option<VolumeInfo>, reported: bool) -> Arc<Met> {
        Arc::new(Met {
            info,
            reported: AtomicBool::new(reported),
        })
    }

    /// Claims the report of its volume: true for the one caller that is to
    /// report it.
    fn claim(&self) -> bool {
        !self.reported.swap(true, Ordering::Relaxed)
    }

    /// Whether `info` was read of this mount: by its mount point and its
    /// filesystem's type. Not by its device, which is the entry's own: a
    /// btrfs subvolume has another than the mount it lies in.
    fn is(&self, info: &VolumeInfo) -> bool {
        self.info
            .as_ref()
            .is_some_and(|met| met.mount_point == info.mount_point && met.fs_type == info.fs_type)
    }
}

/// The mounts a walk has met, by the mount id of the entry it met each at.
///
/// An id names a mount only while it is mounted: Linux gives the one of a
/// mount unmounted to the next one made. So an id met before is no answer
/// alone. What was read of it stands while the mount table has not changed
/// since ([`platform::mount_changes`]). After a change, or where nothing says
/// whether there was one, the mount is read again and compared with each one
/// met on the id ([`Met::is`]): it is one of them, or one met for the first
/// time. Every one is kept, so two workers that read an id before and after a
/// change need no order between them. Mounts whose id is not known (0) stay
/// apart, or all pass for the root's where its id is not known either.
///
/// Cases left:
/// - A mount at the point of another of its type, on its id, passes for it
///   and has no volume row of its own.
/// - A mount that is moved, or has a folder above its point renamed, and is
///   then met again has a row at each of its two points.
/// - An entry whose mount was unmounted after its folder was listed takes the
///   answer of the mount on its id by then, and can take its volume row too.
/// - Where a mount of the same device is at such an entry's place by then,
///   what is read there stands for the entry's id ([`platform::answers_for`]),
///   and so for another mount on it.
#[derive(Debug, Default)]
struct MetMounts(Mutex<HashMap<u64, Vec<MetOn>>>);

/// A mount met on a mount id.
#[derive(Debug)]
struct MetOn {
    met: Arc<Met>,
    /// What [`platform::mount_changes`] gave before the last time it was
    /// read there; `None` where that says nothing of the id's next mount.
    as_of: Option<u64>,
}

impl MetMounts {
    /// The mount of an entry on `mnt_id`: as met before, where `changes`,
    /// asked after the entry was listed, is what it was then; else as `read`
    /// reads it now, which waits for no other worker and holds up none, and
    /// says whether what it read answers for the id
    /// ([`platform::answers_for`]).
    fn meet(
        &self,
        mnt_id: u64,
        changes: Option<u64>,
        read: impl FnOnce() -> (Option<VolumeInfo>, bool),
    ) -> Arc<Met> {
        let standing = {
            let mounts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            mounts.get(&mnt_id).and_then(|on| {
                let on = on
                    .iter()
                    .find(|on| changes.is_some() && on.as_of == changes);
                on.map(|on| Arc::clone(&on.met))
            })
        };
        standing.unwrap_or_else(|| {
            let (info, answers) = read();
            self.keep(mnt_id, changes.filter(|_| answers), info)
        })
    }

    /// The mount `info` was read of, met on `mnt_id` before or now. One that
    /// could not be read is none of those met, and is kept only where it
    /// stands for the id.
    fn keep(&self, mnt_id: u64, as_of: Option<u64>, info: Option<VolumeInfo>) -> Arc<Met> {
        let mut mounts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let on = mounts.entry(mnt_id).or_default();
        if let Some(info) = &info
            && let Some(before) = on.iter_mut().find(|on| on.met.is(info))
        {
            before.as_of = before.as_of.max(as_of);
            return Arc::clone(&before.met);
        }
        let met = Met::new(info, false);
        if met.info.is_some() || as_of.is_some() {
            on.push(MetOn {
                met: Arc::clone(&met),
                as_of,
            });
        }
        met
    }

    /// Claims the report of `volume`, of an entry on `mnt_id` whose mount
    /// could not be read before the walk entered it: false where a mount met
    /// on the id is the one, and is reported.
    fn claim_entered(&self, mnt_id: u64, volume: &VolumeInfo) -> bool {
        self.keep(mnt_id, None, Some(volume.clone())).claim()
    }
}

/// The entry of the root `held` holds, read through its descriptors
/// ([`WalkOptions::held_root`]): `Err` inside for a read that failed,
/// [`WalkError::RootChanged`] for a root no longer of the kind it was held
/// as, or a symbolic link.
fn held_root_entry(
    root: &Path,
    held: &platform::HeldRoot,
    opts: &WalkOptions,
) -> Result<io::Result<Entry>, WalkError> {
    let entry = match platform::held_entry(held, opts) {
        Ok(entry) => entry,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(WalkError::RootChanged {
                path: root.to_owned(),
            });
        }
        Err(e) => return Ok(Err(e)),
    };
    if entry.kind == Kind::Symlink || (entry.kind == Kind::Dir) != held.is_dir() {
        return Err(WalkError::RootChanged {
            path: root.to_owned(),
        });
    }
    Ok(Ok(entry))
}

/// The volume of the walk's root, whose entry has the device and mount id
/// `ident`: read through a held root's descriptors ([`WalkOptions::held_root`]),
/// else by path; `None`, logged ([`unread_volume`]), where it cannot be read.
/// `mounts` is the walk's.
fn root_volume<P: Provider + ?Sized>(
    provider: &P,
    mounts: &platform::WalkMounts,
    root: &Path,
    opts: &WalkOptions,
    (dev, mnt_id): (u64, u64),
) -> Option<VolumeInfo> {
    let mut volume = match opts.held_root.as_deref() {
        Some(held) => platform::held_volume(mounts, held),
        None => provider.volume(root),
    }
    .map_err(|e| unread_volume(root, &e))
    .ok()?;
    // The root's own identity, as every other volume row takes its entry's:
    // on macOS a volume's statfs device can be its volume group's, shared by
    // every volume in the group.
    volume.dev = dev;
    volume.mnt_id = mnt_id;
    volume.reason = None;
    Some(volume)
}

/// Walks `root` with `provider`, delivering every entry to `sink` on this
/// thread. See [`ScanEvent`] for the order of events.
///
/// Workers poll [`WalkOptions::cancel`] before each directory; once it is set
/// the walk stops and returns [`WalkError::Cancelled`]. A panic in a worker
/// is resumed on this thread.
///
/// # Errors
///
/// The root cannot be read, a worker thread cannot start, the walk was
/// cancelled ([`WalkError::Cancelled`]), directory ids ran out, or the root
/// [`WalkOptions::held_root`] holds is not of the kind it was held as
/// ([`WalkError::RootChanged`]).
#[allow(clippy::too_many_lines)] // the root's entry, volume and handle, then the pool
pub fn walk_with<P: Provider + ?Sized>(
    provider: &P,
    root: &Path,
    opts: &WalkOptions,
    mut sink: impl FnMut(ScanEvent),
) -> Result<WalkSummary, WalkError> {
    let mut entry = match &opts.held_root {
        Some(held) => held_root_entry(root, held, opts)?,
        None => provider.root(root, opts),
    }
    .map_err(|source| WalkError::Root {
        path: root.to_owned(),
        source,
    })?;
    let is_dir = entry.kind == Kind::Dir;
    entry.parent = DirId::ROOT;
    entry.dir = is_dir.then_some(DirId::ROOT);
    let threads = match opts.threads {
        0 => provider.default_threads().max(1),
        n => n,
    };
    let mut summary = WalkSummary {
        entries: 1,
        dirs: u64::from(is_dir),
        threads,
        ..WalkSummary::default()
    };
    let mut root_dir = DirHandle::new(DirId::ROOT, Some(root.to_owned()), &entry, None, None);
    root_dir.checked = opts.held_root.is_some();
    if let Some(fd) = opts
        .held_root
        .as_deref()
        .and_then(platform::HeldRoot::dir_fd)
    {
        root_dir.keep_fd(fd);
    }
    let (root_dev, root_mnt_id) = (entry.dev, entry.mnt_id);
    sink(ScanEvent::Entry(entry));
    let mount_table = platform::WalkMounts::default();
    let root_ident = (root_dev, root_mnt_id);
    if let Some(volume) = root_volume(provider, &mount_table, root, opts, root_ident) {
        root_dir.on_automounter = platform::automounter(&volume);
        summary.volumes += 1;
        sink(ScanEvent::Volume(volume));
    }
    if !is_dir {
        return Ok(summary);
    }
    if opts.cancel.load(Ordering::Relaxed) {
        return Err(WalkError::Cancelled);
    }
    let counters = match opts.counters {
        Counters::Listing if !provider.times_listing() => Counters::Off,
        counters => counters,
    };

    let state = Walk {
        provider,
        opts,
        pending: AtomicUsize::new(1),
        #[cfg(not(test))]
        next_dir: AtomicU32::new(1),
        // A test starts the ids near their end, to run out of them.
        #[cfg(test)]
        next_dir: AtomicU32::new(tests::FIRST_DIR.get()),
        out_of_ids: AtomicBool::new(false),
        deep: Arc::new(DeepDirs::new()),
        root_mnt_id,
        joined: if opts.one_file_system {
            provider.joined_volume(root)
        } else {
            None
        },
        mounts: MetMounts::default(),
        root_mount: Met::new(None, true),
        mount_table,
        excludes: Excludes::new(opts),
        containers: containers(provider, opts),
        linked: opts.follow_symlinks.then(LinkedDirs::new),
        hard_links: HardLinks::new(),
        counters,
        slots: (counters != Counters::Off)
            .then(|| (0..threads).map(|_| CachePadded::default()).collect()),
    };
    let run = |job: Job, idx: usize, worker: &Worker<Job>, shared: &PoolShared<Job, Event>| {
        state.run(job, idx, worker, shared);
    };
    let started = || provider.worker_started();
    thread::scope(|scope| {
        let pool = scheduler::start_pool(scope, threads, QUEUED_BATCHES_PER_WORKER, &started, &run)
            .map_err(WalkError::Spawn)?;
        pool.inject(Job::ReadDir(Arc::new(root_dir)));
        let finished = loop {
            match pool.events.recv_timeout(POLL) {
                Ok(Event::Batch(batch)) => deliver(batch, &mut summary, &mut sink),
                // Nothing is left to read: the folders whose links wait are
                // decided, their later links listed and their first ones
                // read, and the walk goes on.
                Ok(Event::Finished) => {
                    let Some(round) = state.hard_links.resolve() else {
                        break true;
                    };
                    summary.skipped_dirs += round.listed.len() as u64;
                    for dir in round.listed {
                        sink(ScanEvent::Skipped {
                            dir,
                            reason: Skip::LaterLink,
                            automount: false,
                        });
                        sink(ScanEvent::DirClosed { dir, errno: None });
                    }
                    if round.entered.is_empty() {
                        break true;
                    }
                    // Counted before they can be taken, as `send` counts.
                    state
                        .pending
                        .fetch_add(round.entered.len(), Ordering::AcqRel);
                    for handle in round.entered {
                        pool.inject(Job::ReadDir(Arc::new(handle)));
                    }
                }
                Err(RecvTimeoutError::Timeout) if !pool.any_finished() => {}
                // A worker that exits in a running pool has panicked; `finish` resumes it.
                Err(_) => break false,
            }
            if opts.cancel.load(Ordering::Relaxed) || state.out_of_ids.load(Ordering::Relaxed) {
                break false;
            }
        };
        if let Err(worker_panic) = pool.finish() {
            panic::resume_unwind(worker_panic);
        }
        // A walk cancelled as it finished is cancelled: Ctrl-C during the
        // last directory still stops the command.
        // A walk that ran out of ids has dropped a directory's batch, even
        // if `Finished` came.
        let finished = finished
            && !opts.cancel.load(Ordering::Relaxed)
            && !state.out_of_ids.load(Ordering::Relaxed);
        if finished {
            summary.clones_unavailable = opts.clones && provider.clones_unavailable(opts);
            state.report_counters(&mut summary);
            Ok(summary)
        } else if state.out_of_ids.load(Ordering::Relaxed) {
            Err(WalkError::TooManyDirectories)
        } else {
            Err(WalkError::Cancelled)
        }
    })
}

/// The identities of the containers under [`WalkOptions::skip_containers`]'s
/// home, as `provider` reads them, so the walk tells them by the same
/// device and inode its entries carry, however it reaches them. A
/// container that is not there, or not a directory, is none.
fn containers<P: Provider + ?Sized>(provider: &P, opts: &WalkOptions) -> Vec<(u64, u64)> {
    let Some(home) = &opts.skip_containers else {
        return Vec::new();
    };
    CONTAINERS
        .iter()
        .filter_map(|rel| provider.root(&home.join(rel), opts).ok())
        .filter(|entry| entry.kind == Kind::Dir)
        .map(|entry| (entry.dev, entry.ino))
        .collect()
}

/// Whether `entry`, listed in `dir`, is on another mount than `dir`: its
/// mount id is not `dir`'s, or its listing marks a mount boundary at it.
fn crossing(dir: &DirHandle, entry: &Entry) -> bool {
    entry.mnt_id != dir.mnt_id || entry.boundary == Boundary::Mount
}

/// Hands one directory's batch to the sink: its entries, its errors, then
/// its close.
fn deliver(batch: Batch, summary: &mut WalkSummary, sink: &mut impl FnMut(ScanEvent)) {
    summary.entries += batch.entries.len() as u64;
    summary.entry_errors += batch.errors.len() as u64;
    for entry in batch.entries {
        summary.dirs += u64::from(entry.dir.is_some());
        sink(ScanEvent::Entry(entry));
    }
    for error in batch.errors {
        sink(ScanEvent::Error(error));
    }
    summary.vanished += batch.vanished.len() as u64;
    summary.excluded += batch.excluded;
    for name in batch.vanished {
        sink(ScanEvent::Vanished {
            dir: batch.dir,
            name: Some(name),
        });
    }
    for volume in batch.volumes {
        summary.volumes += 1;
        summary.mounts_excluded += u64::from(!volume.entered());
        sink(ScanEvent::Volume(volume));
    }
    summary.skipped_dirs += batch.skipped.len() as u64;
    for (dir, reason, automount) in batch.skipped {
        sink(ScanEvent::Skipped {
            dir,
            reason,
            automount,
        });
        sink(ScanEvent::DirClosed { dir, errno: None });
    }
    if batch.closes {
        summary.unreadable_dirs += u64::from(batch.errno.is_some());
        if batch.dir_vanished {
            summary.vanished += 1;
            sink(ScanEvent::Vanished {
                dir: batch.dir,
                name: None,
            });
        }
        sink(ScanEvent::DirClosed {
            dir: batch.dir,
            errno: batch.errno,
        });
    }
}

impl<P: Provider + ?Sized> Walk<'_, P> {
    /// Fills in what the walk counted under [`WalkOptions::counters`].
    fn report_counters(&self, summary: &mut WalkSummary) {
        let Some(slots) = &self.slots else {
            return;
        };
        if self.counters == Counters::Workers {
            summary.workers = slots.iter().map(|slot| slot.counts()).collect();
        }
        let phases =
            slots
                .iter()
                .map(|slot| slot.phases())
                .fold(WalkPhases::default(), |sum, worker| WalkPhases {
                    listing: sum.listing + worker.listing,
                    stat: sum.stat + worker.stat,
                });
        summary.phases =
            (self.provider.times_listing() && phases != WalkPhases::default()).then_some(phases);
    }

    /// Runs one job on worker `idx`.
    fn run(&self, job: Job, idx: usize, worker: &Worker<Job>, shared: &PoolShared<Job, Event>) {
        if self.opts.cancel.load(Ordering::Relaxed) {
            shared.stop();
            return;
        }
        match job {
            Job::ReadDir(dir) => self.read_dir(&dir, worker, shared),
            Job::Stat(split, names) => self.stat(&split, names, worker, shared),
        }
        if let Some(slot) = self.slots.as_ref().and_then(|slots| slots.get(idx)) {
            slot.absorb(counters::take());
        }
        if self.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            shared.events.send(Event::Finished).ok();
        }
    }

    /// Reads one directory, sends its batch, then makes its subdirectories
    /// and any stat jobs stealable: parent first, as upstream's
    /// `Order::ParentFirst`, so the sink sees a directory's entry before
    /// anything inside it. A wide directory is sent in chunks as it is read
    /// ([`Provider::read_dir_streaming`]), unless the cache rules need its
    /// whole listing first.
    fn read_dir(
        &self,
        dir: &Arc<DirHandle>,
        worker: &Worker<Job>,
        shared: &PoolShared<Job, Event>,
    ) {
        let (mut entries, mut errors, mut later) = (Vec::new(), Vec::new(), Vec::new());
        let whole = self.excludes.as_ref().is_some_and(Excludes::wants_listing);
        // The stat jobs made while reading, and whether the ids ran out.
        let mut split: Option<Arc<Split>> = None;
        let mut stopped = false;
        let timer = (self.counters == Counters::Workers).then(Timer::start);
        let read = if whole {
            self.provider
                .read_dir_split(dir, self.opts, &mut entries, &mut errors, &mut later)
        } else {
            let mut flush = |entries: &mut Vec<Entry>,
                             errors: &mut Vec<ScanError>,
                             later: &mut Vec<NameRef>| {
                // The walk's own work, which the provider's time leaves out.
                let flushing = (self.counters != Counters::Off).then(Flushing::start);
                // After a cancel nothing more is sent: the walk is ending.
                if stopped
                    || self.opts.cancel.load(Ordering::Relaxed)
                    || !self.send_chunk(dir, &mut split, entries, errors, later, worker, shared)
                {
                    stopped = true;
                    entries.clear();
                    errors.clear();
                    later.clear();
                }
                if let Some(flushing) = flushing {
                    flushing.stop();
                }
            };
            self.provider.read_dir_streaming(
                dir,
                self.opts,
                &mut entries,
                &mut errors,
                &mut later,
                &mut flush,
            )
        };
        if let Some(timer) = timer {
            let busy = timer.elapsed();
            counters::add(|tally| tally.busy += busy);
        }
        if stopped {
            return;
        }
        let failed = match read {
            Ok(()) => None,
            Err(e) => {
                entries.clear();
                errors.clear();
                later.clear();
                Some(e.raw_os_error().unwrap_or(EIO))
            }
        };
        let mut listing = self.listing(&entries, &errors, &later);
        let mut jobs = Vec::new();
        let Some(adopted) = self.adopt(
            dir,
            listing.as_deref(),
            &mut entries,
            &mut errors,
            &mut jobs,
            shared,
        ) else {
            return;
        };
        // A directory that could not be read, by the error matrix: one that
        // disappeared is vanished, and any other failure, ELOOP,
        // ENAMETOOLONG and EIO included, lists it empty with the error
        // number (its entry was delivered with its parent, so it cannot be
        // dropped, and the unreadable flag and the partial read cover it).
        let (mut errno, mut dir_vanished) = (None, false);
        match failed.map(|e| (e, Failed::of(e))) {
            None => {}
            Some((_, Failed::Vanished)) => dir_vanished = true,
            Some((e, _)) => errno = Some(e),
        }
        Self::split_off(dir, &mut split, &mut listing, &mut later, true, &mut jobs);
        // Stat jobs still running close the directory, with the read's error
        // or its vanishing.
        if let Some(split) = &split {
            if let Some(e) = errno.take() {
                split.errno.store(e, Ordering::Release);
            }
            if std::mem::take(&mut dir_vanished) {
                split.vanished.store(true, Ordering::Release);
            }
        }
        let batch = Batch {
            dir: dir.id,
            entries,
            errors,
            vanished: adopted.vanished,
            dir_vanished,
            excluded: adopted.excluded,
            volumes: adopted.volumes,
            skipped: adopted.skipped,
            closes: split.is_none(),
            errno,
        };
        self.send(batch, jobs, worker, shared);
        match split {
            Some(split) => Self::finish_part(&split, shared),
            None => dir.release_fd(),
        }
    }

    /// Sends what a streaming read of `dir` has read so far, before the
    /// directory is read whole: its entries in a batch that does not close
    /// the directory, and its names left for later as stat jobs of whole
    /// [`STAT_BATCH`]es. `false` when the ids ran out, which stops the walk.
    #[allow(clippy::too_many_arguments)]
    fn send_chunk(
        &self,
        dir: &Arc<DirHandle>,
        split: &mut Option<Arc<Split>>,
        entries: &mut Vec<Entry>,
        errors: &mut Vec<ScanError>,
        later: &mut Vec<NameRef>,
        worker: &Worker<Job>,
        shared: &PoolShared<Job, Event>,
    ) -> bool {
        let mut jobs = Vec::new();
        let Some(adopted) = self.adopt(dir, None, entries, errors, &mut jobs, shared) else {
            return false;
        };
        Self::split_off(dir, split, &mut None, later, false, &mut jobs);
        let batch = Batch {
            dir: dir.id,
            entries: std::mem::take(entries),
            errors: std::mem::take(errors),
            vanished: adopted.vanished,
            dir_vanished: false,
            excluded: adopted.excluded,
            volumes: adopted.volumes,
            skipped: adopted.skipped,
            closes: false,
            errno: None,
        };
        self.send(batch, jobs, worker, shared);
        true
    }

    /// Every name a directory's read listed, when the cache rules need it:
    /// only when a child directory could be a cache by its name.
    fn listing(
        &self,
        entries: &[Entry],
        errors: &[ScanError],
        later: &[NameRef],
    ) -> Option<Arc<HashSet<NameRef>>> {
        let excludes = self.excludes.as_ref().filter(|e| e.wants_listing())?;
        let dirs = entries.iter().filter(|e| e.kind == Kind::Dir);
        if !excludes.may_mark(dirs.map(|e| &e.name).chain(later)) {
            return None;
        }
        let names = entries.iter().map(|e| e.name.clone());
        let names = names.chain(errors.iter().map(|e| e.name.clone()));
        Some(Arc::new(names.chain(later.iter().cloned()).collect()))
    }

    /// Turns `later`, names `dir`'s read left for later, into stat jobs of
    /// [`STAT_BATCH`] names in `jobs`, making `split` (with `listing`) on
    /// the first; a last batch of fewer names only with `all`, else it
    /// stays in `later`.
    fn split_off(
        dir: &Arc<DirHandle>,
        split: &mut Option<Arc<Split>>,
        listing: &mut Option<Arc<HashSet<NameRef>>>,
        later: &mut Vec<NameRef>,
        all: bool,
        jobs: &mut Vec<Job>,
    ) {
        let taken = if all {
            later.len()
        } else {
            later.len() / STAT_BATCH * STAT_BATCH
        };
        if taken == 0 {
            return;
        }
        let rest = later.split_off(taken);
        let names = std::mem::replace(later, rest);
        let split = split.get_or_insert_with(|| {
            Arc::new(Split {
                dir: Arc::clone(dir),
                listing: listing.take(),
                parts: AtomicUsize::new(1),
                errno: AtomicI32::new(0),
                vanished: AtomicBool::new(false),
            })
        });
        for batch in stat_batches(names) {
            split.parts.fetch_add(1, Ordering::AcqRel);
            jobs.push(Job::Stat(Arc::clone(split), batch));
        }
    }

    /// Reads a batch of names a directory's read left for later.
    fn stat(
        &self,
        split: &Split,
        names: Vec<NameRef>,
        worker: &Worker<Job>,
        shared: &PoolShared<Job, Event>,
    ) {
        let (mut entries, mut errors) = (Vec::new(), Vec::new());
        let timer = (self.counters == Counters::Workers).then(Timer::start);
        let read =
            self.provider
                .stat_names(&split.dir, &names, self.opts, &mut entries, &mut errors);
        if let Some(timer) = timer {
            let busy = timer.elapsed();
            counters::add(|tally| tally.busy += busy);
        }
        if let Err(e) = read {
            entries.clear();
            let errno = e.raw_os_error().unwrap_or(EIO);
            errors = names
                .into_iter()
                .map(|name| ScanError {
                    dir: split.dir.id,
                    name,
                    errno,
                })
                .collect();
        }
        let mut jobs = Vec::new();
        let Some(adopted) = self.adopt(
            &split.dir,
            split.listing.as_deref(),
            &mut entries,
            &mut errors,
            &mut jobs,
            shared,
        ) else {
            return;
        };
        let batch = Batch {
            dir: split.dir.id,
            entries,
            errors,
            vanished: adopted.vanished,
            dir_vanished: false,
            excluded: adopted.excluded,
            volumes: adopted.volumes,
            skipped: adopted.skipped,
            closes: false,
            errno: None,
        };
        self.send(batch, jobs, worker, shared);
        Self::finish_part(split, shared);
    }

    /// Whether the directory at `path` holds the `CACHEDIR.TAG` that
    /// --exclude-caches leaves out, when it asks: read by path, which decides
    /// only whether the directory is left out. An MCP tool call's scan never
    /// asks, as it never takes --exclude-caches, nor does a delete plan's
    /// walk, which has no excludes.
    fn tagged(&self, path: &ChildPath<'_>) -> bool {
        self.excludes.as_ref().is_some_and(Excludes::wants_tags)
            && self.provider.cachedir_tag(path.get())
    }

    /// Sets the parent of `dir`'s new entries and errors, follows its
    /// symbolic links under `--follow-symlinks`, leaves out what the
    /// excludes match, numbers its subdirectories and queues a read of each
    /// the walk enters. A directory reached through links is read once
    /// ([`LinkedDirs`]): where the walk reads it through another link, a link
    /// to it stays a link, and a directory listed below a followed link is
    /// left out. Entries that vanished after they were listed leave
    /// `errors`. `listing` is every name `dir` listed, for the cache rules.
    /// Returns `None` when the ids ran out, which stops the walk.
    fn adopt(
        &self,
        dir: &Arc<DirHandle>,
        listing: Option<&HashSet<NameRef>>,
        entries: &mut Vec<Entry>,
        errors: &mut Vec<ScanError>,
        jobs: &mut Vec<Job>,
        shared: &PoolShared<Job, Event>,
    ) -> Option<Adopted> {
        let mut adopted = Adopted::default();
        // Paths relative to the root, built only for globs and ignore rules:
        // the directory's own once, then each entry's after it.
        let by_path = self.excludes.as_ref().filter(|ex| ex.wants_rel());
        let mut rel = by_path.map(|_| Rel::of(dir));
        // An entry the excludes leave out reports nothing, not even that it
        // could not be read or vanished.
        errors.retain(|error| {
            if let (Some(ex), Some(rel)) = (by_path, rel.as_mut())
                && ex.matches(rel.child(&error.name), None)
            {
                return false;
            }
            let gone = Failed::of(error.errno) == Failed::Vanished;
            if gone {
                adopted.vanished.push(error.name.clone());
            }
            !gone
        });
        // The link each directory reached through one was listed as.
        let mut followed = if self.opts.follow_symlinks {
            self.follow_links(dir, rel.as_mut(), entries, errors)
        } else {
            Vec::new()
        };
        let mut left_out = Vec::new();
        // Where an automounter mounts on what this directory lists, asked
        // at its first subdirectory entered.
        let automounts = OnceCell::new();
        for (i, entry) in entries.iter_mut().enumerate() {
            entry.parent = dir.id;
            entry.dir = None;
            let is_dir = entry.kind == Kind::Dir;
            let excluded = self.excludes.as_ref().and_then(|ex| {
                let rel = rel.as_mut().map_or(&[][..], |rel| rel.child(&entry.name));
                ex.excluded(rel, entry, listing)
            });
            if excluded.is_some() {
                adopted.excluded += 1;
                if !is_dir {
                    left_out.push(i);
                    continue;
                }
            }
            if is_dir {
                // A directory reached through a link opens by its resolved
                // path; any other relative to this one's descriptor, while
                // it is kept. Its path is built only if something here asks
                // for it.
                let (target, link) = followed
                    .get_mut(i)
                    .and_then(Option::take)
                    .map_or((None, None), |f| (Some(f.target), Some(f.link)));
                let path = ChildPath::new(dir, &entry.name, target.as_deref());
                // Of one reached through a link, or listed below one that was.
                let linked = self
                    .linked
                    .as_ref()
                    .filter(|_| dir.linked || link.is_some());
                let admitted = match excluded {
                    Some(_) => Some((excluded, false)),
                    None => self.admit(dir, entry, &path, linked, &mut adopted, &automounts),
                };
                drop(path);
                let Some((skip, on_automounter)) = admitted else {
                    match link {
                        Some(link) => *entry = link,
                        None => left_out.push(i),
                    }
                    continue;
                };
                let Some(id) = self.allocate_dir() else {
                    self.out_of_ids.store(true, Ordering::Relaxed);
                    shared.stop();
                    return None;
                };
                entry.dir = Some(id);
                if let Some(reason) = skip {
                    // An automount point not entered for a mount's reason
                    // has no volume to report it: its event says what it is.
                    let automount = matches!(
                        reason,
                        Skip::Network | Skip::OneFileSystem | Skip::BindCycle
                    ) && self.provider.untriggered_automount(entry);
                    adopted.skipped.push((id, reason, automount));
                    continue;
                }
                // A folder with other hard links (HFS+) is read through one
                // link ([`HardLinks`]); a link that waits keeps no
                // descriptor open, and opens below a kept one.
                let hard_linked = entry.share == Share::Hardlink && entry.nlink > 1;
                let parent_fd = dir.kept_fd().filter(|_| target.is_none() && !hard_linked);
                let mut handle = self.child(dir, id, target, entry, parent_fd);
                handle.automount = self.mounts_on_open(dir, entry, on_automounter, &automounts);
                handle.on_automounter = on_automounter;
                if !hard_linked {
                    jobs.push(Job::ReadDir(Arc::new(handle)));
                } else if self.hard_links.meet(dir, entry, handle) {
                    adopted.skipped.push((id, Skip::LaterLink, false));
                }
            }
        }
        if !left_out.is_empty() {
            let mut i = 0;
            entries.retain(|_| {
                let keep = left_out.binary_search(&i).is_err();
                i += 1;
                keep
            });
        }
        for error in errors {
            error.dir = dir.id;
        }
        Some(adopted)
    }

    /// Decides whether the walk enters `entry`, a directory of `dir` at
    /// `path` that the excludes do not leave out, as [`decide`](Self::decide)
    /// answers, and adds what it met and left out to `adopted`; `None` where
    /// the walk reads the directory through another link. `linked` holds the
    /// directories read so, for a directory reached through links, and takes
    /// this one where the walk enters it: recorded earlier, one the walk does
    /// not enter here would be read through no other link either.
    fn admit(
        &self,
        dir: &DirHandle,
        entry: &Entry,
        path: &ChildPath<'_>,
        linked: Option<&LinkedDirs>,
        adopted: &mut Adopted,
        automounts: &OnceCell<Option<VolumeClass>>,
    ) -> Option<(Option<Skip>, bool)> {
        let ident = (entry.dev, entry.ino);
        // Asked first, so that neither its tag nor the mount it is on is read
        // for a directory the walk does not enter here.
        if linked.is_some_and(|dirs| dirs.reads(ident)) {
            return None;
        }
        if self.containers.contains(&ident) {
            adopted.excluded += 1;
            return Some((Some(Skip::Containers), false));
        }
        let met = adopted.volumes.len();
        let (skip, on_automounter) =
            self.decide(dir, entry, path, &mut adopted.volumes, automounts);
        if skip.is_some() {
            return Some((skip, on_automounter));
        }
        // The tag is read only in a directory the walk would enter, so a
        // skipped mount is never touched.
        if self.tagged(path) {
            adopted.excluded += 1;
            for volume in &mut adopted.volumes[met..] {
                volume.reason = Some(Skip::ExcludedCache);
            }
            return Some((Some(Skip::ExcludedCache), on_automounter));
        }
        // Two workers can both come this far with one directory: the first to
        // claim it reads it, and the other turns back, as if it had come
        // later. A volume row the other added stays: the mount's one report
        // was its to give. Where the two came by different mounts of the
        // directory, the row names a mount met and not entered, which does
        // less harm than a mount entered with no row.
        if linked.is_some_and(|dirs| !dirs.claim(ident)) {
            return None;
        }
        Some((None, on_automounter))
    }

    /// Replaces each symbolic link among `entries` with the entry it leads
    /// to, under its own name, and returns, for each entry left, the link a
    /// directory was reached through. A link that loops, one to a directory
    /// on its own path, and one whose target cannot be named
    /// (`ENAMETOOLONG`) or read (`EIO`) become errors of `dir`; one that
    /// leads nowhere stays a link, and so does one the globs or ignore rules
    /// leave out, which is left out unread.
    fn follow_links(
        &self,
        dir: &DirHandle,
        mut relative: Option<&mut Rel>,
        entries: &mut Vec<Entry>,
        errors: &mut Vec<ScanError>,
    ) -> Vec<Option<Box<Followed>>> {
        let mut followed = Vec::with_capacity(entries.len());
        let mut kept = Vec::with_capacity(entries.len());
        // The directory's path, built at its first link.
        let mut dir_path = None;
        for entry in entries.drain(..) {
            let excluded = entry.kind == Kind::Symlink
                && match (self.excludes.as_ref(), relative.as_deref_mut()) {
                    (Some(ex), Some(rel)) => ex.matches(rel.child(&entry.name), Some(false)),
                    _ => false,
                };
            if entry.kind != Kind::Symlink || excluded {
                kept.push(entry);
                followed.push(None);
                continue;
            }
            let path = dir_path
                .get_or_insert_with(|| dir.path())
                .join(entry.name.as_os_str());
            let errno = match self.provider.follow(&path, self.opts) {
                Ok((real, target)) => {
                    let is_dir = target.kind == Kind::Dir;
                    let on_path = is_dir && dir.on_path(target.dev, target.ino);
                    if !on_path {
                        kept.push(Entry {
                            name: entry.name.clone(),
                            ..target
                        });
                        followed.push(is_dir.then(|| {
                            Box::new(Followed {
                                target: real,
                                link: Entry {
                                    parent: dir.id,
                                    dir: None,
                                    ..entry
                                },
                            })
                        }));
                        continue;
                    }
                    libc::ELOOP
                }
                Err(e) => match e.raw_os_error() {
                    Some(errno) if Failed::of(errno) == Failed::OnParent => errno,
                    _ => {
                        kept.push(entry);
                        followed.push(None);
                        continue;
                    }
                },
            };
            errors.push(ScanError {
                dir: dir.id,
                name: entry.name,
                errno,
            });
        }
        *entries = kept;
        followed
    }

    /// Decides whether the walk enters `entry`, a directory of `dir` at
    /// `path` (built only when a mount is met). Never a directory already on
    /// the path (a bind mount of an ancestor, or one the kernel did not
    /// report as a mount); at a mount crossing, never a kernel
    /// pseudo-filesystem, a network one only under `--include-network`, and
    /// under `-x` no mount other than the root's and the one the provider
    /// joins to it ([`Provider::joined_volume`]: the Data volume, in a scan
    /// of macOS's `/`) (a firmlink leads into the volume the root's own is
    /// paired with, so it is no crossing for `-x`); then whatever the
    /// provider skips. An automount point not yet
    /// triggered, which opening would mount, is entered only where a network
    /// mount would be and never under `-x`; it has no volume of its own
    /// until it is mounted, and the mount it still carries is its parent's,
    /// so it is neither classified nor reported. A mount's volume is added
    /// to `volumes` the first time it is met, read in full only when the
    /// walk enters it. `None` enters. Beside it, whether the mount the
    /// directory is on is an automounter's
    /// ([`DirHandle::on_automounter`]): the answer of the mount met here,
    /// where it is a crossing.
    ///
    /// The bind-cycle test ([`DirHandle::on_path`]) compares at most about
    /// [`DEEP`] directories one by one, however deep `dir` lies; a mount is
    /// classified once while the mount table does not change
    /// ([`MetMounts`]), and the classification is kept for the volume row of
    /// a mount that is not entered.
    fn decide(
        &self,
        dir: &DirHandle,
        entry: &Entry,
        path: &ChildPath<'_>,
        volumes: &mut Vec<VolumeInfo>,
        automounts: &OnceCell<Option<VolumeClass>>,
    ) -> (Option<Skip>, bool) {
        let cycle = dir.on_path(entry.dev, entry.ino);
        if !crossing(dir, entry) {
            let skip = if cycle {
                Some(Skip::BindCycle)
            } else {
                self.provider.skip(dir, entry, self.opts)
            };
            return (skip, dir.on_automounter);
        }
        if self.provider.untriggered_automount(entry) {
            let skip = if cycle {
                Some(Skip::BindCycle)
            } else if self.opts.one_file_system {
                Some(Skip::OneFileSystem)
            } else if !self.opts.include_network {
                Some(Skip::Network)
            } else {
                self.provider.skip(dir, entry, self.opts)
            };
            return (skip, false);
        }
        let met = self.met(dir, entry, path);
        let class = met.info.as_ref().map(|info| info.class);
        let on_automounter = met.info.as_ref().is_some_and(platform::automounter);
        let skip = match class {
            _ if cycle => Some(Skip::BindCycle),
            Some(VolumeClass::Kernel) => Some(Skip::Kernel),
            Some(VolumeClass::Network) if !self.opts.include_network => Some(Skip::Network),
            _ if self.opts.one_file_system
                && entry.boundary != Boundary::Firmlink
                && entry.mnt_id != self.root_mnt_id
                && Some(entry.mnt_id) != self.joined =>
            {
                Some(Skip::OneFileSystem)
            }
            _ => self.provider.skip(dir, entry, self.opts),
        };
        // A directory the provider skips is reached another way (a
        // directory of the Data volume through its firmlink, or the other
        // way round), so it reports no volume of its own.
        let provider_skip = skip.is_some_and(|s| s == Skip::Firmlinked);
        if !provider_skip && met.claim() {
            let volume = match skip {
                None if dir.checked => {
                    let automount = self.mounts_on_open(dir, entry, on_automounter, automounts);
                    platform::checked_volume(&self.mount_table, dir, entry, path.target, automount)
                        .ok()
                }
                None => self.provider.volume(path.get()).ok(),
                Some(_) => met.info.clone(),
            };
            if let Some(mut volume) = volume.filter(|volume| {
                met.info.is_some() || self.mounts.claim_entered(entry.mnt_id, volume)
            }) {
                volume.dev = entry.dev;
                volume.mnt_id = entry.mnt_id;
                volume.reason = skip;
                volumes.push(volume);
            }
        }
        (skip, on_automounter)
    }

    /// The handle of `entry`, a directory of `dir` the walk enters, numbered
    /// `id`, deep if it lies [`DEEP`] or more levels below the root
    /// ([`DirHandle::deepen`]). `target` and `parent_fd` are as
    /// [`DirHandle::new`] takes them.
    fn child(
        &self,
        dir: &Arc<DirHandle>,
        id: DirId,
        target: Option<PathBuf>,
        entry: &Entry,
        parent_fd: Option<Arc<platform::DirFd>>,
    ) -> DirHandle {
        let mut handle = DirHandle::new(id, target, entry, Some(Arc::clone(dir)), parent_fd);
        handle.deepen(dir, &self.deep);
        handle
    }

    /// The mount `entry` of `dir` crossed into at `path`, with what
    /// [`Provider::mount_info`] says of it, read the first time the mount is
    /// met and where its id may be another's since ([`MetMounts`]); the
    /// root's as the walk met it first. A checked walk reads it through `dir`'s
    /// descriptor, never by path ([`WalkOptions::held_root`]), but for a
    /// directory a followed link leads to: the link's name is not the
    /// directory's, so its mount is read at the path the link resolved to,
    /// as an unchecked walk reads it.
    fn met(&self, dir: &DirHandle, entry: &Entry, path: &ChildPath<'_>) -> Arc<Met> {
        if entry.mnt_id == self.root_mnt_id {
            return Arc::clone(&self.root_mount);
        }
        let changes = platform::mount_changes(&self.mount_table, entry.mnt_id);
        self.mounts.meet(entry.mnt_id, changes, || {
            let info = if dir.checked && path.target.is_none() {
                platform::checked_mount_info(&self.mount_table, dir, entry).ok()
            } else {
                self.provider.mount_info(path.get(), entry.dev).ok()
            };
            let answers = platform::answers_for(info.as_ref(), entry, path.get());
            (info, answers)
        })
    }

    /// Whether opening `entry`, a directory of `dir` the walk enters, mounts
    /// a filesystem on it, whose root is then what the walk reads
    /// ([`DirHandle::automount`]): an automount point not yet triggered
    /// ([`Provider::untriggered_automount`]); and, never under `-x`, a point
    /// an automounter mounts on with no mark on its entry: the root of an
    /// autofs mount the walk crossed into ([`platform::automounter`]; a
    /// crossing by its mount id where the listing marks no mount's root, as
    /// before Linux 5.8), and a directory listed where such a mount is made
    /// at each name ([`platform::automounts_below`]: an indirect map's keys,
    /// ZFS's snapshots), there only where the walk enters a mount of that
    /// class (a network one under `--include-network`). Anything else
    /// mounted on a directory after its listing is not read.
    /// `on_automounter` is the entry's answer to
    /// [`DirHandle::on_automounter`], which a crossing takes from the mount
    /// it met.
    fn mounts_on_open(
        &self,
        dir: &DirHandle,
        entry: &Entry,
        on_automounter: bool,
        automounts: &OnceCell<Option<VolumeClass>>,
    ) -> bool {
        if self.provider.untriggered_automount(entry) {
            return true;
        }
        if self.opts.one_file_system {
            return false;
        }
        if crossing(dir, entry) {
            return on_automounter;
        }
        match *automounts.get_or_init(|| platform::automounts_below(dir)) {
            Some(VolumeClass::Network) => self.opts.include_network,
            Some(_) => true,
            None => false,
        }
    }

    /// Sends a batch, then makes the jobs it found stealable.
    fn send(
        &self,
        batch: Batch,
        jobs: Vec<Job>,
        worker: &Worker<Job>,
        shared: &PoolShared<Job, Event>,
    ) {
        self.pending.fetch_add(jobs.len(), Ordering::Relaxed);
        if self.counters == Counters::Workers {
            let sent = batch.entries.len() as u64;
            counters::add(|tally| tally.entries += sent);
        }
        if shared.events.send(Event::Batch(batch)).is_err() {
            shared.stop();
            return;
        }
        scheduler::schedule_jobs(jobs, worker, shared);
    }

    /// Marks one part of a split directory done, after its batch was sent;
    /// the last part closes the directory, so the close follows every entry.
    fn finish_part(split: &Split, shared: &PoolShared<Job, Event>) {
        if split.parts.fetch_sub(1, Ordering::AcqRel) == 1 {
            split.dir.release_fd();
            let close = Batch {
                dir: split.dir.id,
                entries: Vec::new(),
                errors: Vec::new(),
                vanished: Vec::new(),
                dir_vanished: split.vanished.load(Ordering::Acquire),
                excluded: 0,
                volumes: Vec::new(),
                skipped: Vec::new(),
                closes: true,
                errno: Some(split.errno.load(Ordering::Acquire)).filter(|&e| e != 0),
            };
            if shared.events.send(Event::Batch(close)).is_err() {
                shared.stop();
            }
        }
    }

    fn allocate_dir(&self) -> Option<DirId> {
        self.next_dir
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .ok()
            .map(DirId::new)
    }
}

/// The folders of `home` that macOS's privacy protections keep from a
/// process without Full Disk Access, those [`full_disk_access_missing`]
/// probes (`~/Library/Mail` and `~/Library/Safari`), that lie below `root`:
/// each as its path relative to `root`, `root` and `home` absolute and
/// resolved. A scan by such a process lists them and cannot read them, as
/// it cannot read a folder its mode closes. On macOS a folder of the Data
/// volume has two paths, as [`reaches`] says, and resolving a path keeps
/// the one given, so a folder is found below `root` by either: a root
/// given as `/System/Volumes/Data/Users/a` holds `/Users/a`'s
/// `Library/Mail`. None on Linux, which has no such protection. A debug
/// build under `DUSCOPE_TEST_TCC=denied` names them on every platform, for
/// the tests.
pub fn privacy_protected_below(root: &Path, home: &Path) -> Vec<PathBuf> {
    platform::privacy_protected_below(root, home)
}

/// Says on the log that the volume of the walk's root, `root`, could not be
/// read, and why (`error`), since no event does: the walk goes on, and
/// records no volume for the root ([`root_volume`]).
fn unread_volume(root: &Path, error: &io::Error) {
    log::warn!(
        "cannot read the volume {} is on: {error}; the scan records no volume for it",
        root.display()
    );
}
