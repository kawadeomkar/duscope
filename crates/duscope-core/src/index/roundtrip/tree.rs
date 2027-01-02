//! The trees the round trip scans. Each is made from a list of picks, which
//! proptest draws and shrinks or the bounded pass enumerates, and read by
//! the real walk ([`duscope_walk::walk_with`]) through [`Tree`], a provider
//! that serves it from memory with the facts a platform's provider reports:
//! every kind, sizes whose sums pass 2^64 - 1, times before 1970, names
//! that are not UTF-8, hard links, folders with more than one hard link,
//! clones, storage flags, owners and modes,
//! directories that cannot be read, entries that cannot be examined or that
//! vanish, mounts of each class the walk enters or leaves alone, bind
//! mounts, firmlinks, subvolumes and automount points. What the scan
//! leaves out it leaves out as `scan` does, through the walk's options
//! ([`Tree::options`]): an exclude glob, which matches the names that start
//! with `x`, a directory's `CACHEDIR.TAG` under `--exclude-caches`, and a
//! home's containers under `--skip-containers`.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use duscope_walk::glob::{Limits, Matcher, Set};
use duscope_walk::{
    AtimeUpdates, Attrs, Boundary, CONTAINERS, CacheRule, DirHandle, DirId, Entry, Flags,
    FsEventsMark, FullAttrs, Kind, NameRef, Normalization, Provider, ScanError, Share, Skip,
    VolumeClass, VolumeInfo, WalkOptions,
};

/// One entry's picks: which open directory holds it, what it is, the
/// ending of its name and a few more choices, its size, and its time.
pub(crate) type Pick = (u16, u8, u8, u64, i64);

/// What the scan as a whole is: whether it collects `--attrs full`, whether
/// the root is a file, the root's path, and the entropy of the volumes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Scene {
    /// `--attrs full`.
    pub(crate) full: bool,
    /// The root is a file: a scan of one file.
    pub(crate) file_root: bool,
    /// Which of [`ROOTS`] the root is at.
    pub(crate) root: u8,
    /// The volumes' sizes, options and marks.
    pub(crate) volumes: u64,
}

/// The roots a scene may be at, one of them not UTF-8.
pub(crate) const ROOTS: [&[u8]; 3] = [b"/r", b"/scan/r\xffoot", b"/"];

/// Name endings, each with the extension `docs/index-format.md` gives a file
/// of that name (the `files.ext` rule); every name starts with a letter and
/// its entry's number, so it is unique in its directory and never a
/// dotfile: `x` for what the exclude glob leaves out, `k` for a cache, `c`
/// for a container, `d` for any other directory and `f` for anything else.
pub(crate) const ENDINGS: [(&[u8], &str); 12] = [
    (b"", ""),
    (b".txt", "txt"),
    (b".TXT", "txt"),
    (b".tar.gz", "tar.gz"),
    (b".Tar.Zst", "tar.zst"),
    (b".\xff", ""),
    (b"\xff\xfe.rs", "rs"),
    (b"caf\xc3\xa9.md", "md"),
    (b".", ""),
    (b".abcdefghijklmnopq", ""),
    (b".abcdefghijklmnop", "abcdefghijklmnop"),
    (b"\xed\xa0\x80.c++", "c++"),
];

/// The largest apparent size a file has: a signed `st_size` stays below
/// 2^63 (`docs/index-format.md`); three huge files pass 2^64 - 1 in a sum.
/// A huge file's allocated size, as the provider reports it, passes 2^63,
/// and the scan bounds it below ([`crate::arena::ALLOCATED_MAX`]).
pub(crate) const SIZE_MAX: u64 = i64::MAX.unsigned_abs();

/// The root's device and mount id.
pub(crate) const ROOT_DEV: u64 = 1;

/// What an entry is, by its pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum What {
    /// A directory the walk reads.
    Dir,
    /// A directory whose read fails with this error number.
    Unreadable(i32),
    /// A directory the walk's options keep it out of, for this reason: an
    /// exclude, a cache rule or a home's container (beyond the two a home
    /// has, an exclude).
    Skipped(Skip),
    /// The root of a mount of this class, on its own device.
    Mount(VolumeClass),
    /// A bind mount: another mount of its parent's device.
    Bind,
    /// A firmlink into another volume.
    Firmlink,
    /// A btrfs subvolume, mounted on its own or not.
    Subvolume { mounted: bool },
    /// An automount point not yet triggered.
    Automount,
    /// A regular file.
    File,
    /// A file with storage flags.
    Flagged(Flags),
    /// An entry of another kind.
    Special(Kind),
    /// A link of one of three hard-linked inodes.
    Hardlink,
    /// A link of one of two folders with more than one hard link (HFS+):
    /// the walk reads each folder through its first link in the scan's
    /// order, and lists every other without entering it
    /// ([`Skip::LaterLink`]).
    LinkedDir,
    /// A member of one of three clone groups.
    Clone,
    /// A file whose blocks may be shared with a clone the scan cannot group.
    MayShare,
    /// A file whose apparent size is near [`SIZE_MAX`], and whose allocated
    /// size is near 2^64 - 1.
    Huge,
    /// An entry its directory lists and the provider cannot examine, with
    /// this error number (2: it vanished).
    Unstatable(i32),
    /// A file the exclude glob leaves out.
    Left,
}

impl What {
    /// The entry a pick's `what` names.
    pub(crate) fn of(what: u8) -> What {
        match what % 32 {
            0..=3 => What::Dir,
            4 => What::Unreadable(13),
            5 => What::Unreadable(if what & 32 == 0 { 2 } else { 5 }),
            6 => What::Skipped(match what / 32 % 3 {
                0 => Skip::Excluded,
                1 => Skip::ExcludedCache,
                _ => Skip::Containers,
            }),
            7 => What::Mount(match what / 32 % 4 {
                0 => VolumeClass::Local,
                1 => VolumeClass::Overlay,
                2 => VolumeClass::Kernel,
                _ => VolumeClass::Network,
            }),
            8 => What::Bind,
            9 => What::Firmlink,
            10 => What::Subvolume {
                mounted: what & 32 != 0,
            },
            11 => What::Automount,
            18 => What::Flagged(Flags::from_bits_truncate(u32::from(what / 32) & 0b1111)),
            19 => What::Special(match what / 32 % 6 {
                0 => Kind::Symlink,
                1 => Kind::Socket,
                2 => Kind::Fifo,
                3 => Kind::Char,
                4 => Kind::Block,
                _ => Kind::Unknown,
            }),
            20..=22 => What::Hardlink,
            23 | 24 => What::Clone,
            25 => What::MayShare,
            26 => What::Huge,
            27 => What::Unstatable(if what & 32 == 0 { 13 } else { 2 }),
            28 => What::Left,
            29 => What::LinkedDir,
            // 12 to 17, 30 and 31.
            _ => What::File,
        }
    }

    /// Whether it is a directory.
    fn is_dir(self) -> bool {
        matches!(
            self,
            What::Dir
                | What::Unreadable(_)
                | What::Skipped(_)
                | What::Mount(_)
                | What::Bind
                | What::Firmlink
                | What::Subvolume { .. }
                | What::Automount
                | What::LinkedDir
        )
    }

    /// Whether the walk lists what it holds: a directory it enters and can
    /// read.
    pub(crate) fn opens(self) -> bool {
        match self {
            What::Dir | What::Bind | What::Firmlink | What::Subvolume { .. } | What::LinkedDir => {
                true
            }
            What::Mount(class) => matches!(class, VolumeClass::Local | VolumeClass::Overlay),
            _ => false,
        }
    }
}

/// One entry of a tree.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    /// Its absolute path.
    pub(crate) path: PathBuf,
    /// What the provider lists for it (the walk sets its parent and id).
    pub(crate) entry: Entry,
    /// Its directory's read fails with this error number.
    pub(crate) read_errno: Option<i32>,
    /// Its parent's read reports it as an error with this number.
    pub(crate) stat_errno: Option<i32>,
    /// The provider tells the walk not to enter it.
    pub(crate) skip: Option<Skip>,
    /// The volume it lies on, in [`Tree::volumes`].
    pub(crate) volume: usize,
    /// Its children, in [`Tree::nodes`].
    pub(crate) children: Vec<usize>,
}

/// A tree, as a provider.
#[derive(Debug, Clone)]
pub(crate) struct Tree {
    /// The root's path.
    pub(crate) root: PathBuf,
    /// Every entry, the root first.
    pub(crate) nodes: Vec<Node>,
    /// Every volume: the root's first, then one for each mount.
    pub(crate) volumes: Vec<VolumeInfo>,
    /// The home's containers, in the order [`CONTAINERS`] names them.
    containers: Vec<usize>,
    /// Each entry by its path's bytes.
    by_path: HashMap<Vec<u8>, usize>,
    /// The scan collects `--attrs full`.
    pub(crate) full: bool,
}

impl Tree {
    /// The tree `picks` make under `scene`.
    pub(crate) fn new(scene: Scene, picks: &[Pick]) -> Tree {
        let root = PathBuf::from(OsStr::from_bytes(
            ROOTS[usize::from(scene.root) % ROOTS.len()],
        ));
        let mut tree = Tree {
            root: root.clone(),
            nodes: Vec::new(),
            volumes: vec![volume(
                scene.volumes,
                ROOT_DEV,
                ROOT_DEV,
                Path::new("/"),
                VolumeClass::Local,
                0,
            )],
            by_path: HashMap::new(),
            containers: Vec::new(),
            full: scene.full,
        };
        let root_what = if scene.file_root {
            What::File
        } else {
            What::Dir
        };
        let root_name = root
            .file_name()
            .map_or(root.as_os_str().as_bytes(), OsStr::as_bytes)
            .to_vec();
        let pick = (0, 0, 0, 4096, 1_700_000_000_000_000_000);
        tree.add(None, root_what, &root_name, &pick, scene.volumes);
        // The directories whose children the walk lists, in the order made.
        let mut open: Vec<usize> = if scene.file_root { Vec::new() } else { vec![0] };
        // The links of folders with more than one, each with whether its
        // folder has another link outside the tree.
        let mut linked: Vec<(usize, bool)> = Vec::new();
        // HFS+ makes no link of a folder below another link (so none inside
        // its own folder), in a volume's root directory, or beside another
        // link of the same folder: the directories at or below a link, and
        // each directory with the folders it holds a link of. A link the
        // picks put in such a place is a folder of its own.
        let mut below_link: HashSet<usize> = HashSet::new();
        let mut links_in: HashSet<(usize, u8)> = HashSet::new();
        for (i, pick) in picks.iter().enumerate() {
            let Some(&parent) = open.get(usize::from(pick.0) % open.len().max(1)) else {
                break;
            };
            let what = match What::of(pick.1) {
                What::Skipped(Skip::Containers) if tree.containers.len() == CONTAINERS.len() => {
                    What::Skipped(Skip::Excluded)
                }
                What::LinkedDir
                    if below_link.contains(&parent)
                        || links_in.contains(&(parent, pick.2 % 2))
                        || tree.is_volume_root(parent) =>
                {
                    What::Dir
                }
                what => what,
            };
            let (ending, _) = ENDINGS[usize::from(pick.2) % ENDINGS.len()];
            let letter = match what {
                What::Skipped(Skip::Excluded) | What::Left => 'x',
                What::Skipped(Skip::ExcludedCache) => 'k',
                What::Skipped(Skip::Containers) => 'c',
                w if w.is_dir() => 'd',
                _ => 'f',
            };
            let mut name = format!("{letter}{i}").into_bytes();
            name.extend_from_slice(ending);
            let at = tree.add(Some(parent), what, &name, pick, scene.volumes);
            if what == What::Skipped(Skip::Containers) {
                tree.containers.push(at);
            }
            if what == What::LinkedDir {
                linked.push((at, pick.2 & 4 != 0));
                links_in.insert((parent, pick.2 % 2));
            }
            if what == What::LinkedDir || below_link.contains(&parent) {
                below_link.insert(at);
            }
            if what.opens() {
                open.push(at);
            }
        }
        tree.link_folders(&linked);
        tree
    }

    /// Whether the directory `at` is its volume's root.
    fn is_volume_root(&self, at: usize) -> bool {
        let node = &self.nodes[at];
        self.volumes[node.volume].mount_point == node.path
    }

    /// Gives the links of each folder with more than one (`linked`, each
    /// with whether its folder has a link outside the tree, as its first
    /// link says) the one link count a stat of any of them reads: as many
    /// as the tree holds of them, and one more for a link outside it. A
    /// folder with one link in the tree has another outside. What a link
    /// holds is its own: the walk reads one link of a folder and never
    /// looks in the others, whatever they would hold.
    fn link_folders(&mut self, linked: &[(usize, bool)]) {
        let mut folders: HashMap<(u64, u64), (u32, bool)> = HashMap::new();
        for &(at, outside) in linked {
            let entry = &self.nodes[at].entry;
            folders
                .entry((entry.dev, entry.ino))
                .or_insert((0, outside))
                .0 += 1;
        }
        for &(at, _) in linked {
            let entry = &mut self.nodes[at].entry;
            let (count, outside) = folders[&(entry.dev, entry.ino)];
            entry.nlink = (count + u32::from(outside)).max(2);
        }
    }

    /// Adds the entry `what`, named `name`, under `parent`; its index.
    #[allow(clippy::too_many_lines)] // each kind of entry, in `What`'s order
    fn add(
        &mut self,
        parent: Option<usize>,
        what: What,
        name: &[u8],
        pick: &Pick,
        seed: u64,
    ) -> usize {
        let at = self.nodes.len();
        let path = match parent {
            Some(p) => self.nodes[p].path.join(OsStr::from_bytes(name)),
            None => self.root.clone(),
        };
        let (_, _, choice, size, time) = *pick;
        // Sizes a file can have: up to 16 TiB, but for the huge sparse ones.
        let size = size % (1 << 44);
        let on = parent.map_or(0, |p| self.nodes[p].volume);
        let (dev, mnt_id) = (self.volumes[on].dev, self.volumes[on].mnt_id);
        // A new volume for a mount, numbered by the entry.
        let fresh = 100 + u64::try_from(at).unwrap_or(u64::MAX);
        let new_volume = |tree: &mut Tree, dev: u64, mnt_id: u64, class: VolumeClass| {
            let mount_point = match what {
                // The volume behind a firmlink is mounted elsewhere.
                What::Firmlink => PathBuf::from("/System/Volumes/Data"),
                _ => path.clone(),
            };
            tree.volumes
                .push(volume(seed, dev, mnt_id, &mount_point, class, fresh));
            tree.volumes.len() - 1
        };
        let mut volume_at = on;
        let mut boundary = Boundary::None;
        let mut flags = Flags::empty();
        let (mut entry_dev, mut entry_mnt) = (dev, mnt_id);
        match what {
            What::Mount(class) => {
                volume_at = new_volume(self, fresh, fresh, class);
                (entry_dev, entry_mnt) = (fresh, fresh);
                boundary = Boundary::Mount;
                flags |= Flags::MOUNT_ROOT;
            }
            What::Bind => {
                volume_at = new_volume(self, dev, fresh, VolumeClass::Local);
                entry_mnt = fresh;
                boundary = Boundary::Bind;
                flags |= Flags::MOUNT_ROOT;
            }
            What::Firmlink => {
                volume_at = new_volume(self, fresh, fresh, VolumeClass::Local);
                (entry_dev, entry_mnt) = (fresh, fresh);
                boundary = Boundary::Firmlink;
            }
            What::Subvolume { mounted } => {
                boundary = Boundary::Subvolume;
                flags |= Flags::SUBVOLUME;
                entry_dev = fresh;
                if mounted {
                    volume_at = new_volume(self, fresh, fresh, VolumeClass::Local);
                    entry_mnt = fresh;
                    flags |= Flags::MOUNT_ROOT;
                } else {
                    // On its parent's mount, with a device of its own: a
                    // volume that is no mount, which only its entries name.
                    let mut sub = self.volumes[on].clone();
                    sub.dev = fresh;
                    self.volumes.push(sub);
                    volume_at = self.volumes.len() - 1;
                }
            }
            // An autofs mount point, untriggered: its own device, which
            // the walk does not enter (no `MOUNT_ROOT`: nothing is mounted
            // on it yet).
            What::Automount => {
                volume_at = new_volume(self, fresh, fresh, VolumeClass::Local);
                (entry_dev, entry_mnt) = (fresh, fresh);
                boundary = Boundary::Mount;
            }
            What::Flagged(f) => flags |= f,
            What::Clone => {
                flags |= Flags::MAY_SHARE;
                if choice & 64 != 0 {
                    flags |= Flags::SHARES_ALL;
                }
            }
            What::MayShare => flags |= Flags::MAY_SHARE,
            What::Huge => flags |= Flags::SPARSE,
            _ => {}
        }
        if what.is_dir() && choice & 128 != 0 {
            // A compressed directory (APFS, btrfs): a storage flag of its own.
            flags |= Flags::COMPRESSED;
        }
        let kind = match what {
            w if w.is_dir() => Kind::Dir,
            What::Special(kind) => kind,
            _ => Kind::File,
        };
        let apparent = match (what, kind) {
            (What::Huge, _) => SIZE_MAX - size,
            (_, Kind::Dir) => 64 + (size & 0xfff),
            _ => size,
        };
        let allocated = match what {
            What::Huge => u64::MAX - 4095 - (size & 0xfff),
            What::Flagged(f) if f.contains(Flags::DATALESS) => 0,
            What::Special(_) => 0,
            _ if choice & 3 == 3 => size,
            _ => apparent.checked_next_multiple_of(4096).unwrap_or(u64::MAX),
        };
        let (share, nlink, ino) = match what {
            What::Hardlink => {
                let group = u64::from(choice % 3);
                (
                    Share::Hardlink,
                    [2, 3, 9][usize::from(choice / 3 % 3)],
                    7_000_000 + group,
                )
            }
            What::Clone => (
                Share::Clone(1 + u64::from(choice % 3)),
                1,
                9_000_000 + fresh,
            ),
            What::MayShare => (Share::MayShare, 1, 9_000_000 + fresh),
            // Its link count is the folder's, set once the tree is made
            // ([`Tree::link_folders`]).
            What::LinkedDir => (Share::Hardlink, 2, 8_000_000 + u64::from(choice % 2)),
            w if w.is_dir() => (Share::None, 2, 9_000_000 + fresh),
            _ => (Share::None, 1, 9_000_000 + fresh),
        };
        let full = self.full.then(|| FullAttrs {
            atime_ns: time.rotate_left(7),
            btime_ns: (choice & 16 == 0).then(|| time.wrapping_sub(1)),
            mode: if kind == Kind::Dir {
                0o040_755
            } else {
                0o100_600 | u32::from(choice)
            },
            uid: u32::from(choice) * 1000,
            gid: u32::MAX - u32::from(choice),
        });
        let entry = Entry {
            name: NameRef::new(name),
            parent: DirId::ROOT,
            dir: None,
            kind,
            apparent,
            allocated,
            mtime_ns: time,
            ctime_ns: time.rotate_right(11),
            nlink,
            dev: entry_dev,
            ino,
            mnt_id: entry_mnt,
            share,
            boundary,
            flags,
            full,
        };
        self.by_path
            .insert(path.as_os_str().as_bytes().to_vec(), at);
        self.nodes.push(Node {
            path,
            entry,
            read_errno: match what {
                What::Unreadable(errno) => Some(errno),
                _ => None,
            },
            stat_errno: match what {
                What::Unstatable(errno) => Some(errno),
                _ => None,
            },
            skip: match what {
                What::Skipped(skip) => Some(skip),
                _ => None,
            },
            volume: volume_at,
            children: Vec::new(),
        });
        if let Some(p) = parent {
            self.nodes[p].children.push(at);
        }
        at
    }

    /// The entry at `path`.
    fn at(&self, path: &Path) -> io::Result<&Node> {
        self.by_path
            .get(path.as_os_str().as_bytes())
            .map(|&i| &self.nodes[i])
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    /// The home whose containers the walk skips.
    fn home() -> &'static Path {
        Path::new("/home-of-the-round-trip")
    }

    /// The walk's options, as `scan` sets them: `attrs`, two threads, an
    /// exclude glob for the names that start with `x` (anywhere below the
    /// root, as the binary compiles `--exclude`), `--exclude-caches` with a
    /// cache rule that matches no name (so the tags alone decide), and
    /// `--skip-containers` for [`Tree::home`].
    pub(crate) fn options(attrs: Attrs) -> WalkOptions {
        let glob = |pattern: &str| {
            globset::GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .unwrap_or_else(|e| panic!("{pattern}: {e}"))
        };
        WalkOptions {
            attrs,
            threads: 2,
            excludes: Set::new(&[glob("**/x*")], Limits::Shell)
                .unwrap_or_else(|e| panic!("the exclude glob: {e}")),
            exclude_caches: vec![CacheRule {
                name: Matcher::new(glob("no cache has this name"), Limits::Shell)
                    .unwrap_or_else(|e| panic!("the cache rule: {e}")),
                markers: vec!["no-marker".into()],
            }],
            skip_containers: Some(Tree::home().to_owned()),
            ..WalkOptions::default()
        }
    }

    /// `node`'s entry as a read with `opts` gives it.
    fn listed(node: &Node, opts: &WalkOptions) -> Entry {
        let mut entry = node.entry.clone();
        if opts.attrs != Attrs::Full {
            entry.full = None;
        }
        entry
    }
}

/// A volume of class `class`, mounted at `mount_point`, its sizes, options,
/// space and history mark drawn from `seed` and `salt`.
fn volume(
    seed: u64,
    dev: u64,
    mnt_id: u64,
    mount_point: &Path,
    class: VolumeClass,
    salt: u64,
) -> VolumeInfo {
    let bits = seed.rotate_left(u32::try_from(salt % 64).unwrap_or(0)) ^ salt;
    let read = bits & 1 == 0;
    VolumeInfo {
        dev,
        mnt_id,
        mount_point: mount_point.to_owned(),
        fs_type: match class {
            VolumeClass::Overlay => "overlay".to_owned(),
            VolumeClass::Kernel => "proc".to_owned(),
            VolumeClass::Network => "nfs".to_owned(),
            _ => ["apfs", "ext4", "btrfs", "zfs"][usize::try_from(bits >> 1 & 3).unwrap_or(0)]
                .to_owned(),
        },
        class,
        read_only: bits & 8 != 0,
        case_sensitive: [None, Some(true), Some(false)]
            [usize::try_from(bits >> 4 & 1).unwrap_or(0) + usize::from(bits & 32 != 0)],
        normalization: if bits & 64 == 0 {
            Normalization::None
        } else {
            Normalization::Insensitive
        },
        options: match bits >> 7 & 3 {
            0 => Vec::new(),
            1 => vec!["rw".to_owned()],
            _ => vec![
                "ro".to_owned(),
                "noatime".to_owned(),
                "x-gvfs-show".to_owned(),
            ],
        },
        // Each of the facts, or none read; a provider decides it from the
        // options, which the index keeps apart from it.
        atime_updates: [
            None,
            Some(AtimeUpdates::EveryRead),
            Some(AtimeUpdates::Daily),
            Some(AtimeUpdates::FirstRead),
            Some(AtimeUpdates::Never),
        ][usize::try_from((bits >> 11) % 5).unwrap_or(0)],
        total_bytes: if read { bits | 1 << 63 } else { 0 },
        free_bytes: if read { bits >> 3 } else { 0 },
        // Unread, the used bytes may still be read as 0, as macOS's record
        // of a mount with no blocks gives them.
        used_bytes: if read {
            Some(bits.rotate_left(9))
        } else {
            (bits & 1 << 14 != 0).then_some(0)
        },
        space: (bits & 512 != 0).then(|| "disk3".to_owned()),
        reason: None,
        fsevents: (bits & 1024 != 0).then(|| FsEventsMark {
            uuid: format!(
                "{:08X}-0000-4000-8000-{:012X}",
                bits >> 32,
                bits & 0xffff_ffff_ffff
            ),
            event_id: bits | 1 << 63,
            os_build: "25A354".to_owned(),
        }),
    }
}

impl Provider for Tree {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let node = self.at(&dir.path())?;
        if let Some(errno) = node.read_errno {
            return Err(io::Error::from_raw_os_error(errno));
        }
        for &child in &node.children {
            let child = &self.nodes[child];
            match child.stat_errno {
                Some(errno) => errs.push(ScanError {
                    dir: dir.id(),
                    name: child.entry.name.clone(),
                    errno,
                }),
                None => out.push(Tree::listed(child, opts)),
            }
        }
        Ok(())
    }

    fn cachedir_tag(&self, dir: &Path) -> bool {
        self.at(dir)
            .is_ok_and(|node| node.skip == Some(Skip::ExcludedCache))
    }

    fn joined_volume(&self, _root: &Path) -> Option<u64> {
        None
    }

    /// A mount boundary on an entry that is no mount's root, as Linux reads
    /// one.
    fn untriggered_automount(&self, entry: &Entry) -> bool {
        entry.boundary == Boundary::Mount && !entry.flags.contains(Flags::MOUNT_ROOT)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        Ok(self.volumes[self.at(path)?.volume].clone())
    }

    /// The root, or one of the home's containers, which the walk asks for
    /// by path under `--skip-containers`.
    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        if let Ok(rel) = path.strip_prefix(Tree::home()) {
            let at = CONTAINERS
                .iter()
                .position(|c| Path::new(c) == rel)
                .and_then(|i| self.containers.get(i))
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            return Ok(Tree::listed(&self.nodes[*at], opts));
        }
        Ok(Tree::listed(self.at(path)?, opts))
    }

    fn default_threads(&self) -> usize {
        2
    }
}
