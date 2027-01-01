//! What the index must hold, read from the scan itself: the arena, its
//! roll-up and charges, and the metadata the scan was saved with. Each rule
//! is the format's (`docs/index-format.md`), spelt here with its own
//! literal bits and texts, never through the writer's constants or helpers
//! nor the reader's, so that a change made to both sides of the file still
//! shows. The arena's records are destructured whole: a field added to one
//! of them does not compile here until this file says what the index holds
//! of it.

use std::collections::HashMap;

use duscope_walk::{Boundary, DirId, Flags, FullAttrs, Kind, Skip};

use super::Scanned;
use super::tree::{ENDINGS, ROOTS};
use crate::arena::{CTIME_UNKNOWN, DirRec, EntryIdx, EntryView, NLINK_UNKNOWN};
use crate::query::Node;

/// The `files.kind` and `dirs` texts of a kind (`docs/index-format.md`,
/// `files`): `file`, `symlink`, and `other` for every other kind.
pub(super) fn kind_text(kind: Kind) -> &'static str {
    match kind {
        Kind::Dir => "dir",
        Kind::File => "file",
        Kind::Symlink => "symlink",
        Kind::Socket | Kind::Fifo | Kind::Char | Kind::Block | Kind::Unknown => "other",
    }
}

/// The kind a node read back from a saved scan has: the format keeps
/// `file`, `symlink` and `other`, which reads as [`Kind::Unknown`].
pub(super) fn kind_read(kind: Kind) -> Kind {
    match kind {
        Kind::Dir | Kind::File | Kind::Symlink => kind,
        Kind::Socket | Kind::Fifo | Kind::Char | Kind::Block | Kind::Unknown => Kind::Unknown,
    }
}

/// `scan_volumes.reason` for a skip (`docs/index-format.md`).
pub(super) fn reason_text(skip: Skip) -> &'static str {
    match skip {
        Skip::Firmlinked => "firmlinked",
        Skip::Kernel => "kernel",
        Skip::Network => "network",
        Skip::OneFileSystem => "one_file_system",
        Skip::BindCycle => "bind_cycle",
        Skip::Excluded => "excluded",
        Skip::ExcludedCache => "excluded_cache",
        Skip::Containers => "skipped_containers",
        Skip::LaterLink => "later_link",
    }
}

/// The storage flags of `docs/index-format.md` (`flags`, bits 0 to 7) of
/// an entry the walk flagged `flags`, each flag by the format's literal
/// bit, so that a walk flag moved to another bit shows: `sparse` 1,
/// `compressed` 2, `dataless` 4, `purgeable` 8, `may_share` 16,
/// `shares_all` 32, `mount_root` 64, `subvolume` 128. A walk flag the
/// format does not name stops the round trip.
pub(super) fn storage_bits(flags: Flags) -> u32 {
    let named = [
        (Flags::SPARSE, 1),
        (Flags::COMPRESSED, 2),
        (Flags::DATALESS, 4),
        (Flags::PURGEABLE, 8),
        (Flags::MAY_SHARE, 16),
        (Flags::SHARES_ALL, 32),
        (Flags::MOUNT_ROOT, 64),
        (Flags::SUBVOLUME, 128),
    ];
    let unnamed = named
        .iter()
        .fold(flags, |rest, &(flag, _)| rest.difference(flag));
    assert!(
        unnamed.is_empty(),
        "a flag the format does not name: {unnamed:?}"
    );
    named
        .iter()
        .filter(|&&(flag, _)| flags.contains(flag))
        .map(|&(_, bit)| bit)
        .sum()
}

/// `files.ext` of a file the tree named: the extension its ending has
/// ([`ENDINGS`], which spells the format's rule case by case), as the
/// tree names it or as a `.gpscan` does (UTF-8, read lossily), which keeps
/// each ending's extension. A root's name has no dot, and so no extension.
pub(super) fn ext(name: &[u8]) -> &'static str {
    let named = |bytes: &[u8], given: &[u8]| {
        bytes == given || String::from_utf8_lossy(bytes).as_bytes() == given
    };
    if name == b"/"
        || ROOTS
            .iter()
            .any(|root| (0..root.len()).any(|at| named(&root[at..], name)))
    {
        return "";
    }
    let ending = name
        .get(1..)
        .map(|rest| {
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            &rest[digits..]
        })
        .unwrap_or_default();
    ENDINGS
        .iter()
        .find(|(bytes, _)| named(bytes, ending))
        .map_or_else(
            || panic!("no ending for the name {name:?}"),
            |&(_, ext)| ext,
        )
}

/// An unsigned value as the index stores it: the signed 64-bit integer
/// with the same bits (`docs/index-format.md`, Conventions).
pub(super) fn bits(value: u64) -> i64 {
    i64::from_ne_bytes(value.to_ne_bytes())
}

/// A directory's facts the arena holds of it.
pub(super) struct DirFacts<'a> {
    pub(super) view: EntryView<'a>,
    pub(super) rec: DirRec,
    pub(super) dir: DirId,
}

/// The scan's facts of every entry, by pre-order id, and what the format
/// derives from them.
pub(super) struct Want<'a> {
    pub(super) s: &'a Scanned,
    /// Each directory's device (`dirs.dev`): the volume the walk read it
    /// on, that of the innermost crossing at or above it, else the root's.
    pub(super) devs: HashMap<u32, u64>,
    /// Each directory's crossing, where one starts.
    pub(super) crossings: HashMap<EntryIdx, Boundary>,
    /// Whether the scan is an import (`scan_meta.source` `import:<format>`).
    pub(super) imported: bool,
}

impl<'a> Want<'a> {
    pub(super) fn new(s: &'a Scanned) -> Want<'a> {
        let crossings: HashMap<EntryIdx, (u64, Boundary)> = s
            .arena
            .crossings()
            .iter()
            .map(|c| (c.entry, (c.dev, c.boundary)))
            .collect();
        let mut devs: HashMap<u32, u64> = HashMap::new();
        for id in 0..s.len() {
            let view = s.view(id);
            if view.dir.is_none() {
                continue;
            }
            let dev = match crossings.get(&view.idx) {
                Some(&(dev, _)) => dev,
                None if id == 0 => s.arena.root_volume().0,
                None => devs[&s.parent_id(id)],
            };
            devs.insert(id, dev);
        }
        Want {
            s,
            devs,
            crossings: crossings.into_iter().map(|(e, (_, b))| (e, b)).collect(),
            imported: s.meta.source.starts_with("import:"),
        }
    }

    /// The directory facts of entry `id`, if it is one.
    pub(super) fn dir(&self, id: u32) -> Option<DirFacts<'a>> {
        let view = self.s.view(id);
        let dir = view.dir?;
        Some(DirFacts {
            view,
            rec: *self.s.arena.dir(dir),
            dir,
        })
    }

    /// `dirs.flags` of directory `id`: its storage flags (bits 0 to 7),
    /// 256 for a firmlink, 512 for totals that are an upper bound, 16384
    /// for an automount point not entered, and 1024 for an exclude, 2048
    /// for a cache rule, 1024 and 8192 for a skipped container.
    pub(super) fn dir_flags(&self, id: u32) -> u32 {
        let facts = self
            .dir(id)
            .unwrap_or_else(|| panic!("{id} is no directory"));
        let mut flags = storage_bits(facts.view.flags);
        if self.crossings.get(&facts.view.idx) == Some(&Boundary::Firmlink) {
            flags |= 256;
        }
        if facts.rec.flags & DirRec::UPPER_BOUND != 0 {
            flags |= 512;
        }
        if facts.rec.flags & DirRec::AUTOMOUNT != 0 {
            flags |= 16384;
        }
        match self.s.arena.skipped().get(&facts.dir) {
            Some(Skip::Excluded) => flags |= 1024,
            Some(Skip::ExcludedCache) => flags |= 2048,
            Some(Skip::Containers) => flags |= 1024 | 8192,
            _ => {}
        }
        flags
    }

    /// `files.flags` of file `id`: its storage flags, and 4096 for a later
    /// link of an inode.
    pub(super) fn file_flags(&self, id: u32) -> u32 {
        let view = self.s.view(id);
        let later = self.s.rollup.charges().linked_away(view.idx);
        storage_bits(view.flags) | if later { 4096 } else { 0 }
    }

    /// `ctime` as stored: NULL for an import's entry, whose file held none
    /// ([`CTIME_UNKNOWN`]); a scan's as read.
    pub(super) fn ctime(&self, ctime: i64) -> Option<i64> {
        (!self.imported || ctime != CTIME_UNKNOWN).then_some(ctime)
    }

    /// `nlink` as stored: NULL for an import's hard link whose file gave
    /// no count ([`NLINK_UNKNOWN`]).
    pub(super) fn nlink(&self, nlink: u32) -> Option<u32> {
        (!self.imported || nlink != NLINK_UNKNOWN).then_some(nlink)
    }

    /// `dirs.vanished` of the directory `dir`: the entries of its that the
    /// scan saw vanish, as the arena counted them; NULL for an import,
    /// whose file keeps no such count.
    pub(super) fn vanished(&self, dir: DirId) -> Option<u64> {
        (!self.imported).then(|| self.s.arena.vanished_in(dir))
    }

    /// `atime` and `btime` as stored: those `--attrs full` read, none for
    /// an import, which holds neither.
    pub(super) fn times(&self, full: Option<FullAttrs>) -> (Option<i64>, Option<i64>) {
        match full {
            Some(f) if !self.imported => (Some(f.atime_ns), f.btime_ns),
            _ => (None, None),
        }
    }

    /// Entry `id` as the reader's node of it holds it, and the name its row
    /// holds (the root directory's row holds the root's path). A
    /// directory's sizes and counts are its subtree's; a file's its own.
    pub(super) fn node(&self, id: u32) -> (Node, Vec<u8>) {
        let EntryView {
            idx,
            name,
            kind,
            apparent,
            allocated,
            mtime_ns,
            ctime_ns,
            flags,
            parent: _,
            dir,
            nlink,
        } = self.s.view(id);
        let full = self.s.arena.full(idx);
        let (atime_ns, btime_ns) = self.times(full);
        let charges = self.s.rollup.charges();
        let parent = if id == 0 { 0 } else { self.s.parent_id(id) };
        let ctime_ns = self.ctime(ctime_ns).unwrap_or(CTIME_UNKNOWN);
        let Some(dir) = dir else {
            let depth = if id == 0 {
                0
            } else {
                u32::from(self.dir(parent).map_or(0, |p| p.rec.depth)) + 1
            };
            let node = Node {
                id,
                parent,
                depth,
                kind: kind_read(kind),
                allocated,
                apparent,
                file_count: 1,
                dir_count: 0,
                mtime_ns,
                max_mtime_ns: mtime_ns,
                ctime_ns,
                atime_ns,
                btime_ns,
                mode: full.map(|f| f.mode),
                nlink: self.nlink(nlink).unwrap_or(0),
                charged: charges.charged(idx),
                linked_away: charges.linked_away(idx),
                flags: Flags::from_bits_truncate(flags.bits()),
                upper_bound: false,
                unreadable: false,
                automount: false,
                files_end: id,
                last_id: id,
            };
            return (node, name.to_vec());
        };
        let DirRec {
            cum_apparent,
            cum_allocated,
            max_mtime_ns,
            entry: _,
            n_files,
            n_dirs,
            last_id,
            files_end,
            depth,
            flags: rolled,
        } = *self.s.arena.dir(dir);
        let node = Node {
            id,
            parent,
            depth: u32::from(depth),
            kind: Kind::Dir,
            allocated: cum_allocated,
            apparent: cum_apparent,
            file_count: u64::from(n_files),
            dir_count: u64::from(n_dirs) + 1,
            mtime_ns,
            max_mtime_ns,
            ctime_ns,
            atime_ns,
            btime_ns,
            mode: full.map(|f| f.mode),
            nlink: 0,
            charged: true,
            linked_away: false,
            flags,
            upper_bound: rolled & DirRec::UPPER_BOUND != 0,
            unreadable: rolled & DirRec::UNREADABLE != 0,
            automount: rolled & DirRec::AUTOMOUNT != 0,
            files_end,
            last_id,
        };
        let name = if id == 0 {
            self.s.meta.root.clone()
        } else {
            name.to_vec()
        };
        (node, name)
    }

    /// The path of entry `id` below the root, as its components.
    pub(super) fn components(&self, id: u32) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut at = id;
        while at != 0 {
            out.push(self.s.view(at).name.to_vec());
            at = self.s.parent_id(at);
        }
        out.reverse();
        out
    }

    /// The absolute path of entry `id`.
    pub(super) fn abs_path(&self, id: u32) -> Vec<u8> {
        let mut path = self.s.meta.root.clone();
        for name in self.components(id) {
            if path.last() != Some(&b'/') {
                path.push(b'/');
            }
            path.extend_from_slice(&name);
        }
        path
    }
}
