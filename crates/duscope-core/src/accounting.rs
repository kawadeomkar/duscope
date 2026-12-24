//! Charging shared blocks once: hard links and APFS clones.
//!
//! A hard-linked non-directory (`nlink > 1`, GNU du's rule) is one inode
//! reached from several places: its bytes are charged to the link with the
//! lowest pre-order id, so two scans of an unchanged tree charge the same
//! directory and `diff` reports no phantom moves. A clone group (one APFS
//! clone id) is charged the same way: the lowest member carries the bytes,
//! and every other member that shares all its blocks with the group is not
//! charged. A file that may share blocks but names no group makes its
//! ancestors' totals an upper bound.
//!
//! Every link site is recorded, for `explain`'s `links_outside_subtree`.

use std::collections::{HashMap, HashSet, hash_map};
use std::mem::size_of;

use duscope_walk::{DirId, Flags, VolumeClass};

use crate::arena::{Arena, DirRec, EntryIdx};
use crate::rollup::RollUp;

/// The link sites of one hard-linked inode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardlinkGroup {
    /// The inode's device.
    pub dev: u64,
    /// The inode number.
    pub ino: u64,
    /// The link count the filesystem reported.
    pub nlink: u32,
    /// Every link site the scan saw, lowest pre-order id first; the first
    /// carries the bytes.
    pub sites: Vec<EntryIdx>,
}

/// The members of one clone group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneGroup {
    /// The members' device.
    pub dev: u64,
    /// The clone id.
    pub clone_id: u64,
    /// Every member, lowest pre-order id first; the first carries the bytes.
    pub members: Vec<EntryIdx>,
}

/// What charging decided. It keeps 4 bytes per hard link and per clone,
/// and a bit per entry: the groups are read back from the arena.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Charges {
    /// Entries whose bytes are not in their ancestors' `cum_allocated`.
    uncharged: EntrySet,
    /// Entries uncharged as later links of an inode, whose apparent size
    /// is also left out of `cum_apparent`.
    linked_away: EntrySet,
    /// Indexes of the arena's hard-linked files, by device, inode number
    /// and pre-order id; an overlay's are left out.
    links: Vec<u32>,
    /// Indexes of the arena's clone members, by device, clone id and
    /// pre-order id; later links of an inode are left out.
    clones: Vec<u32>,
    /// `cum_du_compatible` of the directories where it differs from
    /// `cum_allocated`: the ancestors of an uncharged clone.
    du_compatible: HashMap<DirId, u64>,
}

impl Charges {
    /// Whether `entry`'s bytes count in its ancestors' totals.
    pub fn charged(&self, entry: EntryIdx) -> bool {
        !self.uncharged.contains(entry)
    }

    /// Whether `entry` is a later link of an inode, whose apparent size is
    /// left out of its ancestors' totals too (an uncharged clone's is not).
    pub fn linked_away(&self, entry: EntryIdx) -> bool {
        self.linked_away.contains(entry)
    }

    /// The hard-linked inodes, by device and inode number.
    pub fn hardlinks<'a>(&'a self, arena: &'a Arena) -> impl Iterator<Item = HardlinkGroup> + 'a {
        groups(&self.links, move |i| {
            let link = arena.linked_at(i);
            ((link.dev, link.ino), link.entry)
        })
        .map(|((dev, ino), sites)| HardlinkGroup {
            dev,
            ino,
            nlink: arena.entry(sites[0]).nlink,
            sites,
        })
    }

    /// The clone groups, by device and clone id.
    pub fn clones<'a>(&'a self, arena: &'a Arena) -> impl Iterator<Item = CloneGroup> + 'a {
        groups(&self.clones, move |i| {
            let clone = arena.cloned_at(i);
            ((clone.dev, clone.clone_id), clone.entry)
        })
        .map(|((dev, clone_id), members)| CloneGroup {
            dev,
            clone_id,
            members,
        })
    }

    /// The directory's allocated bytes deduplicated by hard link but not by
    /// clone: what `du` reports, on APFS and ext4 alike.
    pub fn du_compatible(&self, arena: &Arena, dir: DirId) -> u64 {
        self.du_compatible
            .get(&dir)
            .copied()
            .unwrap_or_else(|| arena.dir(dir).cum_allocated)
    }

    /// The bytes the charges hold on the heap.
    pub fn heap_bytes(&self) -> usize {
        self.uncharged.heap_bytes()
            + self.linked_away.heap_bytes()
            + (self.links.capacity() + self.clones.capacity()) * size_of::<u32>()
            + self.du_compatible.capacity() * size_of::<(DirId, u64)>()
    }
}

/// A set of entries, a bit each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EntrySet(Vec<u64>);

impl EntrySet {
    /// An empty set for an arena of `len` entries.
    fn new(len: usize) -> EntrySet {
        EntrySet(vec![0; len.div_ceil(64)])
    }

    fn insert(&mut self, entry: EntryIdx) {
        let i = entry.index();
        if let Some(word) = self.0.get_mut(i / 64) {
            *word |= 1 << (i % 64);
        }
    }

    fn contains(&self, entry: EntryIdx) -> bool {
        let i = entry.index();
        self.0
            .get(i / 64)
            .is_some_and(|word| word & (1 << (i % 64)) != 0)
    }

    fn heap_bytes(&self) -> usize {
        self.0.capacity() * size_of::<u64>()
    }
}

/// The runs of `order` that share a key, with their entries: `item` gives
/// an index's key and entry.
fn groups<'a>(
    order: &'a [u32],
    item: impl Fn(usize) -> ((u64, u64), EntryIdx) + 'a,
) -> impl Iterator<Item = ((u64, u64), Vec<EntryIdx>)> + 'a {
    let mut rest = order;
    std::iter::from_fn(move || {
        let (key, _) = item(*rest.first()? as usize);
        let len = rest
            .iter()
            .take_while(|&&i| item(i as usize).0 == key)
            .count();
        let entries = rest[..len].iter().map(|&i| item(i as usize).1).collect();
        rest = &rest[len..];
        Some((key, entries))
    })
}

/// Sorts `order`, indexes into one of the arena's side lists, by the
/// group key `item` gives, then each group by pre-order id. The sort reads
/// one side record per key and no pre-order id; only the groups, a few
/// entries each, read ids. It allocates nothing: the sort keeps 4 bytes a
/// link, where cached keys would take 16 to 24 more.
fn sort_groups(order: &mut [u32], rollup: &RollUp, item: impl Fn(usize) -> ((u64, u64), EntryIdx)) {
    order.sort_unstable_by_key(|&i| item(i as usize).0);
    let mut rest = &mut order[..];
    while let Some(&first) = rest.first() {
        let key = item(first as usize).0;
        let len = rest
            .iter()
            .take_while(|&&i| item(i as usize).0 == key)
            .count();
        let (group, tail) = rest.split_at_mut(len);
        if len > 1 {
            group.sort_unstable_by_key(|&i| rollup.id_of(item(i as usize).1));
        }
        rest = tail;
    }
}

/// `0..len` as `u32` indexes; the arena holds fewer than 2^32 entries.
fn indexes(len: usize) -> impl Iterator<Item = u32> {
    (0..u32::try_from(len).unwrap_or(u32::MAX)).take(len)
}

/// Charges hard links and clones once, adjusting the cumulative fields the
/// roll-up computed with every entry's bytes counted.
///
/// Its time is linear in the entries, beside the sorts of the links and of
/// the clone members: the bytes leaving the totals are summed at each
/// entry's directory and carried up in one pass over the directories
/// ([`Takeout`]), and a mark climbs from an entry only to the first
/// directory that holds it. Walking from each entry to the root took the
/// entries times their depth: 268 million steps for 65,536 links of one
/// inode below 4,096 directories.
pub fn charge(arena: &mut Arena, rollup: &RollUp) -> Charges {
    let mut charges = Charges {
        uncharged: EntrySet::new(arena.len()),
        linked_away: EntrySet::new(arena.len()),
        ..Charges::default()
    };
    // Inode numbers are not stable across an overlay's layers, so its
    // links are not deduplicated.
    let overlays: HashSet<u64> = arena
        .volumes()
        .iter()
        .filter(|v| v.class == VolumeClass::Overlay)
        .map(|v| v.dev)
        .collect();

    // Every link of an inode after its first leaves its ancestors'
    // cum_apparent and cum_allocated, and so cum_du_compatible, which is
    // cum_allocated before the clones' bytes come out.
    let mut links = Vec::with_capacity(arena.linked_len());
    links.extend(
        indexes(arena.linked_len())
            .filter(|&i| !overlays.contains(&arena.linked_at(i as usize).dev)),
    );
    sort_groups(&mut links, rollup, |i| {
        let link = arena.linked_at(i);
        ((link.dev, link.ino), link.entry)
    });
    let mut linked_away = Takeout::new(arena);
    let mut previous = None;
    for &i in &links {
        let link = arena.linked_at(i as usize);
        if previous.replace((link.dev, link.ino)) == Some((link.dev, link.ino)) {
            charges.uncharged.insert(link.entry);
            charges.linked_away.insert(link.entry);
            let rec = arena.record(link.entry);
            let (apparent, allocated) = rec.sizes();
            linked_away.add(rec.parent(), apparent, allocated);
        }
    }
    linked_away.apply(arena, rollup);
    charges.links = links;

    // A later link of a cloned inode is uncharged already.
    let mut clones = Vec::with_capacity(arena.cloned_len());
    clones.extend(indexes(arena.cloned_len()).filter(|&i| {
        !charges
            .linked_away
            .contains(arena.cloned_at(i as usize).entry)
    }));
    sort_groups(&mut clones, rollup, |i| {
        let clone = arena.cloned_at(i);
        ((clone.dev, clone.clone_id), clone.entry)
    });
    let mut clone_uncharged = Vec::new();
    let mut previous = None;
    for &i in &clones {
        let clone = arena.cloned_at(i as usize);
        if previous.replace((clone.dev, clone.clone_id)) != Some((clone.dev, clone.clone_id)) {
            continue;
        }
        // A member that no longer shares every block keeps its own
        // bytes; what it still shares makes the totals an upper bound.
        if arena.entry(clone.entry).flags.contains(Flags::SHARES_ALL) {
            charges.uncharged.insert(clone.entry);
            clone_uncharged.push(clone.entry);
        } else {
            mark_upper_bound(arena, clone.entry);
        }
    }
    charges.clones = clones;
    let may_share: Vec<EntryIdx> = arena.may_share().collect();
    for entry in may_share {
        mark_upper_bound(arena, entry);
    }

    // The uncharged clones' ancestors keep cum_du_compatible as it is now,
    // then their bytes leave cum_allocated. A directory kept already has
    // its ancestors kept, since each climb goes on to the root but where
    // it meets one.
    let mut cloned_away = Takeout::new(arena);
    for &entry in &clone_uncharged {
        climb(arena, entry, |dir, rec| {
            match charges.du_compatible.entry(dir) {
                hash_map::Entry::Occupied(_) => false,
                hash_map::Entry::Vacant(kept) => {
                    kept.insert(rec.cum_allocated);
                    true
                }
            }
        });
        let rec = arena.record(entry);
        cloned_away.add(rec.parent(), 0, rec.sizes().1);
    }
    cloned_away.apply(arena, rollup);
    charges
}

/// Bytes to take out of the totals of every directory above some entries,
/// summed at each entry's directory: 16 bytes a directory from the first
/// entry added, and a bit an entry while they are taken out.
struct Takeout {
    /// The directories there are.
    dirs: usize,
    /// Apparent and allocated bytes by directory; empty until one is
    /// added.
    sums: Vec<[u64; 2]>,
}

impl Takeout {
    fn new(arena: &Arena) -> Takeout {
        Takeout {
            dirs: arena.dir_count(),
            sums: Vec::new(),
        }
    }

    /// Adds an entry's bytes to those `dir` takes out, `dir` being the
    /// directory it is in.
    fn add(&mut self, dir: DirId, apparent: u64, allocated: u64) {
        if self.sums.is_empty() {
            self.sums = vec![[0; 2]; self.dirs];
        }
        if let Some(sum) = self.sums.get_mut(dir.index()) {
            sum[0] = sum[0].saturating_add(apparent);
            sum[1] = sum[1].saturating_add(allocated);
        }
    }

    /// Takes each numbered directory's sum, its subdirectories' carried
    /// into it, out of its totals: the directories in reverse pre-order,
    /// so that each comes after every directory below it, each adding its
    /// sum into its parent's. A total that walking from each entry to the
    /// root would take below zero is 0, as it was: taking bytes out one
    /// entry at a time at 0 or all at once is the same. An entry outside
    /// the numbered tree (in a directory whose entry never arrived) was
    /// counted in no total and is taken out of none.
    fn apply(self, arena: &mut Arena, rollup: &RollUp) {
        let mut sums = self.sums;
        if sums.is_empty() {
            return;
        }
        // The directories' pre-order ids, a bit each, read from the
        // highest down.
        let mut ids = vec![0u64; rollup.len().div_ceil(64)];
        for dir in 0..arena.dir_count() {
            let dir = DirId::new(u32::try_from(dir).unwrap_or(u32::MAX));
            if !arena.has_dir(dir) {
                continue;
            }
            let id = rollup.id_of(EntryIdx::from_raw(arena.dir(dir).entry)) as usize;
            if let Some(word) = ids.get_mut(id / 64) {
                *word |= 1 << (id % 64);
            }
        }
        for (at, &word) in ids.iter().enumerate().rev() {
            let mut word = word;
            while word != 0 {
                let bit = 63 - word.leading_zeros();
                word &= !(1 << bit);
                let id = at * 64 + bit as usize;
                let rec = arena.record(rollup.entry_at(u32::try_from(id).unwrap_or(u32::MAX)));
                let (Some(dir), parent) = (rec.dir(), rec.parent()) else {
                    continue;
                };
                let sum = sums[dir.index()];
                if sum == [0; 2] {
                    continue;
                }
                let totals = arena.dir_mut(dir);
                totals.cum_apparent = totals.cum_apparent.saturating_sub(sum[0]);
                totals.cum_allocated = totals.cum_allocated.saturating_sub(sum[1]);
                // The root, id 0, has no parent to carry into.
                if id > 0 {
                    let up = &mut sums[parent.index()];
                    up[0] = up[0].saturating_add(sum[0]);
                    up[1] = up[1].saturating_add(sum[1]);
                }
            }
        }
    }
}

/// Calls `f` on every directory above `entry`, its parent first, up to the
/// root or until `f` returns false; on none when the root is not a
/// directory.
fn climb(arena: &mut Arena, entry: EntryIdx, mut f: impl FnMut(DirId, &mut DirRec) -> bool) {
    if arena.dir_count() == 0 {
        return;
    }
    let mut dir = arena.record(entry).parent();
    while f(dir, arena.dir_mut(dir)) && dir != DirId::ROOT {
        dir = arena
            .record(EntryIdx::from_raw(arena.dir(dir).entry))
            .parent();
    }
}

/// Marks every directory above `entry` as an upper bound, up to the first
/// marked already: every directory above that one is, since each mark
/// goes on to the root but where it meets one.
fn mark_upper_bound(arena: &mut Arena, entry: EntryIdx) {
    climb(arena, entry, |_, rec| {
        let unmarked = rec.flags & DirRec::UPPER_BOUND == 0;
        rec.flags |= DirRec::UPPER_BOUND;
        unmarked
    });
}

#[cfg(test)]
mod tests;
