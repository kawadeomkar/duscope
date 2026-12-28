//! `diff`: what changed between two scans of one tree.
//!
//! The two trees are walked together, a directory's children matched by
//! name: its files first, then its subdirectories, each bytewise, as both
//! scans number them. A name in one scan only is `added` or `removed`, one
//! entry however large its subtree (`collapsed_count` says how many entries
//! it holds); a name in both whose kind differs is `kind_changed`; a file
//! whose own size changed by at least `--min-delta` is `grown` or
//! `shrunk`. With `--depth`, a directory at that depth is compared whole,
//! and the changes beneath it are its own row's; the totals still count
//! every one. An entry added or removed counts its bytes as the totals do
//! (a later hard link, an uncharged clone counts nothing), so two scans of
//! an unchanged tree differ nowhere, and a hard link that takes the charge
//! from its original leaves the original unchanged. There is no rename
//! detection: a renamed directory is one `removed` and one `added` entry.
//!
//! What the two scans do not both hold is not compared. A directory one
//! scan read and the other did not (an exclude, a cache rule or
//! `--skip-containers` kept it out, it is a mount the scan did not enter or
//! an automount point it did not mount, or it could not be read) is no row,
//! and nothing below it is compared: it is counted apart, with its bytes in
//! each scan ([`LeftOut`], [`Apart`]). Against an import, so is an entry its
//! file's format cannot hold (a `.gpscan` leaves out entries of no bytes and
//! the later links of a hard-linked file, and holds no bytes a directory
//! takes itself); a name the format writes another way is matched as it
//! writes it, and an entry of a kind it cannot hold is compared as a file
//! of its size. The totals leave out what is counted
//! apart, `net_bytes` too.

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use duscope_walk::Kind;

use super::ties::{Decided, Place, Places, Spell, Speller};
use super::{Best, Node, Page, SizeKind, TreeView, joined, kind_name, remain};
use crate::envelope::{DiffEntry, DiffTotals, name_fields, path_fields};
use crate::index::Index;
use crate::index::reader::Held;

/// `diff`'s default `--min-delta`: 1 MiB.
pub const DEFAULT_MIN_DELTA: u64 = 1 << 20;

/// What `diff` was asked.
#[derive(Debug, Clone)]
pub struct DiffQuery {
    /// `--min-delta`: smaller growth or shrinkage is left out.
    pub min_delta: u64,
    /// `--depth`: directories at this depth are compared whole.
    pub depth: Option<u32>,
    /// The size compared.
    pub size: SizeKind,
    /// `--limit`; `None` returns every row.
    pub limit: Option<usize>,
}

/// Why a scan did not read what the other did, or why the file an import
/// was read from cannot hold an entry the other scan holds: what `diff`
/// counts apart is counted by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// A directory an exclude pattern kept the scan out of.
    Excluded,
    /// A directory a cache rule kept the scan out of (`--exclude-caches`).
    ExcludedCache,
    /// A directory `--skip-containers` kept the scan out of.
    SkippedContainers,
    /// The mount point of a filesystem the scan did not enter (`-x`, a
    /// network or a kernel filesystem).
    NotEntered,
    /// An automount point the scan did not mount.
    Automount,
    /// A directory the scan could not read.
    Unreadable,
    /// An entry of the other scan the import's file cannot hold.
    NotHeld,
    /// The bytes a directory of the other scan takes itself, which the
    /// import's file does not hold: what it holds below it is compared.
    OwnBytes,
}

impl Cause {
    /// Every cause, in the order [`Apart::causes`] gives them.
    pub const ALL: [Cause; 8] = [
        Cause::Excluded,
        Cause::ExcludedCache,
        Cause::SkippedContainers,
        Cause::NotEntered,
        Cause::Automount,
        Cause::Unreadable,
        Cause::NotHeld,
        Cause::OwnBytes,
    ];
}

/// A format a scan can be imported from that holds less than a scan, by
/// what it cannot hold ([`Format::cannot_hold`], [`Format::spelled`],
/// [`Format::stand_in`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// The `.gpscan` of `GrandPerspective`, as `export` writes it and
    /// `GrandPerspective` does: no entry of no bytes in its measure (a folder
    /// with nothing under it among them), no later link of a hard-linked
    /// file (nor, in bytes on disk, a clone charged elsewhere); names as
    /// UTF-8, tab, line feed and carriage return written as a space and
    /// other control characters as `?`; folders and files alone, and a
    /// folder with no bytes of its own.
    Gpscan,
    /// ncdu's JSON, and gdu's: every entry and its name, but the kind of
    /// one that is not a regular file only where the file gives its mode
    /// (otherwise `notreg`, read as an unknown kind).
    Ncdu,
}

impl Format {
    /// The format of a saved scan's `scan_meta.source`; `None` for a scan,
    /// and for an import from a format that holds what a scan does.
    fn of(source: &str) -> Option<Format> {
        match source {
            "import:gpscan" => Some(Format::Gpscan),
            "import:ncdu" | "import:gdu" => Some(Format::Ncdu),
            _ => None,
        }
    }

    /// Whether the format leaves any entry out.
    fn leaves_out(self) -> bool {
        self == Format::Gpscan
    }

    /// Whether it holds the bytes a directory takes itself: a `.gpscan`
    /// gives files alone a size.
    fn holds_own_bytes(self) -> bool {
        self != Format::Gpscan
    }

    /// Whether the format leaves out `node`, an entry of another scan. The
    /// measure a `.gpscan` was written in is not recorded, so an entry of
    /// no bytes in either is one it may have left out.
    fn cannot_hold(self, node: &Node) -> bool {
        match self {
            Format::Gpscan => {
                node.allocated == 0 || node.apparent == 0 || (!node.is_dir() && !node.charged)
            }
            Format::Ncdu => false,
        }
    }

    /// `name` as the format writes it, when that is another name.
    fn spelled(self, name: &[u8]) -> Option<Vec<u8>> {
        if self != Format::Gpscan {
            return None;
        }
        let text = String::from_utf8_lossy(name);
        let written: String = text
            .chars()
            .map(|c| match c {
                '\t' | '\n' | '\r' => ' ',
                c if c < ' ' || c == '\u{7f}' => '?',
                c => c,
            })
            .collect();
        (written.as_bytes() != name).then(|| written.into_bytes())
    }

    /// The kind the format gives an entry of a kind it cannot hold, other
    /// than a directory.
    fn stand_in(self) -> Kind {
        match self {
            Format::Gpscan => Kind::File,
            Format::Ncdu => Kind::Unknown,
        }
    }
}

/// What one of the two scans did not read that its entries do not say
/// themselves: the directories it listed and did not enter for an exclude,
/// a cache rule, `--skip-containers` or a mount; and, for an import, the
/// format of its file. A directory it could not read, or an automount point
/// it did not mount, its own entry says ([`Node::unreadable`],
/// [`Node::automount`]). Built once for each scan ([`left_out`]), so that
/// the walk never asks the index of a directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// Those directories, by their ids in the view compared, in id order,
    /// each with why.
    dirs: Vec<(u32, Cause)>,
    /// The format of the file the scan was imported from, where it holds
    /// less than a scan.
    format: Option<Format>,
}

impl LeftOut {
    /// Why the scan did not read `dir`, a directory of the view compared,
    /// when it did not.
    fn dir(&self, dir: &Listed) -> Option<Cause> {
        if !self.dirs.is_empty()
            && let Ok(at) = self.dirs.binary_search_by_key(&dir.id, |&(id, _)| id)
        {
            return Some(self.dirs[at].1);
        }
        dir.unread
    }
}

/// What the saved scan `index` did not read at and below `base`, the entry
/// it is compared from, by the ids of the view of it there
/// ([`super::Subtree`]): the directories its excludes, its cache rules and
/// `--skip-containers` kept it out of ([`Index::excluded`]), and the mount
/// points of the volumes it did not enter ([`Index::volumes`], the one
/// record of a mount `-x` left out); and, for an import, its file's format
/// (`scan_meta.source`). A few reads of the index, however large the scan.
pub fn left_out(index: &Index, base: u32) -> LeftOut {
    let last = index.node(base).last_id;
    let within = |id: u32| (base..=last).contains(&id).then(|| id - base);
    let mut dirs: Vec<(u32, Cause)> = index
        .excluded()
        .into_iter()
        .filter_map(|(id, why)| {
            let cause = match why {
                "excluded_cache" => Cause::ExcludedCache,
                "skipped_containers" => Cause::SkippedContainers,
                _ => Cause::Excluded,
            };
            within(id).map(|id| (id, cause))
        })
        .collect();
    for volume in index.volumes().into_iter().filter(|v| !v.entered) {
        let path = Path::new(OsStr::from_bytes(&volume.mount_point));
        let found = index.below_root(path).and_then(|rel| index.lookup(rel));
        if let Some(id) = found.and_then(within) {
            dirs.push((id, Cause::NotEntered));
        }
    }
    // A mount point an exclude kept the scan out of is excluded; the sort
    // keeps the order of equal ids.
    dirs.sort_by_key(|&(id, _)| id);
    dirs.dedup_by_key(|&mut (id, _)| id);
    LeftOut {
        dirs,
        format: Format::of(&index.meta().source),
    }
}

/// What `diff` counted apart: for each cause, how many entries of each
/// scan, each directory once however much it holds, and their bytes in
/// each scan, in the size compared. An entry the old scan's file cannot
/// hold is the new scan's, and is counted as the old scan's cause: the
/// scan whose cause it is left it out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Apart {
    /// By the scan that left them out (the old, the new), then by cause in
    /// [`Cause::ALL`]'s order.
    counts: [[u64; 8]; 2],
    /// Their bytes in the old scan.
    pub old_bytes: u64,
    /// Their bytes in the new scan.
    pub new_bytes: u64,
}

impl Apart {
    /// How many entries were counted apart.
    pub fn count(&self) -> u64 {
        self.counts.iter().flatten().sum()
    }

    /// Whether nothing was.
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Each cause something was counted apart for: whether the old scan
    /// left it out (else the new), the cause, and how many entries; the old
    /// scan's first, each scan's in [`Cause::ALL`]'s order.
    pub fn causes(&self) -> impl Iterator<Item = (bool, Cause, u64)> + '_ {
        [true, false].into_iter().flat_map(move |old| {
            Cause::ALL
                .into_iter()
                .zip(self.counts[usize::from(!old)])
                .filter(|&(_, n)| n > 0)
                .map(move |(cause, n)| (old, cause, n))
        })
    }

    /// Counts one entry apart for `cause`, which the old scan left out (or
    /// the new), with its bytes in each scan.
    fn add(&mut self, old: bool, cause: Cause, (old_bytes, new_bytes): (u64, u64)) {
        let at = Cause::ALL.iter().position(|&c| c == cause).unwrap_or(0);
        self.counts[usize::from(!old)][at] += 1;
        self.old_bytes = self.old_bytes.saturating_add(old_bytes);
        self.new_bytes = self.new_bytes.saturating_add(new_bytes);
    }
}

/// What a change is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Added,
    Removed,
    KindChanged,
    Grown,
    Shrunk,
}

impl What {
    /// The change as the row spells it.
    fn as_str(self) -> &'static str {
        match self {
            What::Added => "added",
            What::Removed => "removed",
            What::KindChanged => "kind_changed",
            What::Grown => "grown",
            What::Shrunk => "shrunk",
        }
    }
}

/// A change found, before it is spelled as a row: 40 bytes, held for
/// each change ranked among the first `--limit` so far, or for every one
/// with no limit.
#[derive(Debug, Clone)]
struct Change {
    what: What,
    /// The entry in the new scan, or the old one for `removed`.
    id: u32,
    /// For `removed`, the directory of the new scan at its parent's path,
    /// which the walk matched with that parent.
    under: u32,
    /// Its bytes in the old scan; 0 for `added`, which has none.
    old_bytes: u64,
    /// Its bytes in the new scan; 0 for `removed`, which has none.
    new_bytes: u64,
    /// Whether it is a directory added or removed, which `entries`
    /// counts: a flag, not an `Option`, so that a change takes 40 bytes.
    whole_dir: bool,
    /// The entries such a directory holds, it included; 0 for any other.
    entries: u64,
}

impl Change {
    fn delta(&self) -> i128 {
        i128::from(self.new_bytes) - i128::from(self.old_bytes)
    }

    /// Its bytes in the old scan, unless it was added.
    fn before(&self) -> Option<u64> {
        (self.what != What::Added).then_some(self.old_bytes)
    }

    /// Its bytes in the new scan, unless it was removed.
    fn after(&self) -> Option<u64> {
        (self.what != What::Removed).then_some(self.new_bytes)
    }
}

/// `diff`'s rows, ranked and not yet built: each change in order, with
/// its path, and what the page says of them. Rows are built one at a time
/// from it ([`DiffRows::rows`]), each read from the scan its entry is in,
/// for a writer that streams them, or all at once ([`DiffRows::page`]).
#[derive(Debug, Clone)]
pub struct DiffRows {
    /// Rows matched before `--limit`.
    pub total_count: u64,
    /// Whether rows remain after these.
    pub truncated: bool,
    /// What the two scans do not both hold, counted apart: in no row and
    /// in none of the totals.
    pub apart: Apart,
    /// The changes listed, in order, each with its path: relative to its
    /// scan's root, or whole when the two scans' roots differ.
    changes: Vec<(Box<[u8]>, Change)>,
    /// Whether the paths are whole.
    whole: bool,
}

impl DiffRows {
    /// How many rows there are.
    pub fn len(&self) -> usize {
        self.changes.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// The row at `at`, counted from 0, read from `old` (a `removed` entry)
    /// or `new`.
    pub fn row(
        &self,
        old: &(impl TreeView + ?Sized),
        new: &(impl TreeView + ?Sized),
        at: usize,
    ) -> DiffEntry {
        let (spelled, c) = &self.changes[at];
        let (node, name, root) = if c.what == What::Removed {
            (old.node(c.id), old.name(c.id), old.root_path())
        } else {
            (new.node(c.id), new.name(c.id), new.root_path())
        };
        let path_bytes = if self.whole {
            spelled.to_vec()
        } else {
            joined(root, spelled)
        };
        let (name, name_raw) = name_fields(&name);
        let (path, path_raw) = path_fields(&path_bytes);
        DiffEntry {
            path,
            path_bytes,
            name,
            name_raw,
            change: c.what.as_str(),
            kind: kind_name(node.kind),
            old_bytes: c.before(),
            new_bytes: c.after(),
            delta_bytes: i64::try_from(c.delta()).unwrap_or(i64::MAX),
            collapsed_count: c.whole_dir.then_some(c.entries),
            path_raw,
        }
    }

    /// The rows in order, each built as it is read.
    pub fn rows<'a, O: TreeView + ?Sized, N: TreeView + ?Sized>(
        &'a self,
        old: &'a O,
        new: &'a N,
    ) -> impl Iterator<Item = DiffEntry> + 'a {
        (0..self.changes.len()).map(move |at| self.row(old, new, at))
    }

    /// The page: every row built.
    pub fn page(
        self,
        old: &(impl TreeView + ?Sized),
        new: &(impl TreeView + ?Sized),
    ) -> Page<DiffEntry> {
        Page {
            entries: self.rows(old, new).collect(),
            total_count: self.total_count,
            next: None,
            truncated: self.truncated,
        }
    }
}

/// The changes from `old` to `new`, two views of one tree, largest first
/// by the size of the change, ties by path; and the totals.
pub fn diff(
    old: &(impl TreeView + ?Sized),
    new: &(impl TreeView + ?Sized),
    q: &DiffQuery,
) -> (Page<DiffEntry>, DiffTotals) {
    let (rows, totals) = diff_rows(old, new, q);
    (rows.page(old, new), totals)
}

/// [`diff`]'s rows, ranked and not yet built, and the totals; only what
/// the entries say themselves of what a scan did not read is counted apart
/// ([`diff_rows_apart`]).
pub fn diff_rows(
    old: &(impl TreeView + ?Sized),
    new: &(impl TreeView + ?Sized),
    q: &DiffQuery,
) -> (DiffRows, DiffTotals) {
    let none = LeftOut::default();
    diff_rows_apart(old, new, q, (&none, &none))
}

/// [`diff`]'s rows, ranked and not yet built, and the totals, with what
/// each scan did not read beside the entries' own word ([`left_out`], the
/// old scan's then the new's) counted apart.
pub fn diff_rows_apart(
    old: &(impl TreeView + ?Sized),
    new: &(impl TreeView + ?Sized),
    q: &DiffQuery,
    left_out: (&LeftOut, &LeftOut),
) -> (DiffRows, DiffTotals) {
    // Largest first, the path deciding among equal changes, and the order
    // the walk found them in among equal paths. The two roots are one path,
    // two scans of one tree, and then the paths below it order the rows as
    // the whole paths do.
    let whole = old.root_path().as_os_str() != new.root_path().as_os_str();
    let mut found = Found {
        best: Best::new(q.limit.unwrap_or(usize::MAX), false),
        every: q.limit.is_none().then(Vec::new),
        totals: DiffTotals::default(),
        odd: false,
        left_out,
        apart: Apart::default(),
    };
    if !old.is_empty() && !new.is_empty() {
        walk(old, new, q, &mut found);
    }
    let mut totals = found.totals;
    // Each scan's total, less what is counted apart in it.
    let new_total = size_of(new, 0, q.size).saturating_sub(found.apart.new_bytes);
    let old_total = size_of(old, 0, q.size).saturating_sub(found.apart.old_bytes);
    totals.net_bytes = signed(new_total) - signed(old_total);
    let places = Changes {
        old,
        new,
        whole,
        odd: found.odd,
        old_paths: RefCell::new(Speller::new(Spell::Rel)),
        new_paths: RefCell::new(Speller::new(Spell::Rel)),
    };
    // With no limit every change is listed: each one's path, spelled in
    // the order the walk found them, each from the one before it, takes
    // the place of the empty one it was found with, and the changes are
    // sorted by size, then path, the walk's order among equals, as the
    // selection orders them.
    let (total_count, changes) = if let Some(mut every) = found.every {
        for (path, change) in &mut every {
            *path = places.spell(change).into_boxed_slice();
        }
        every.sort_by(|a, b| {
            let (x, y) = (a.1.delta().abs(), b.1.delta().abs());
            y.cmp(&x).then_with(|| a.0.cmp(&b.0))
        });
        (every.len() as u64, every)
    } else {
        let mut changes: Vec<(Box<[u8]>, Change)> = Vec::new();
        let total_count = found.best.offered();
        found.best.each_sorted(&places, |path, change| {
            changes.push((path.into_boxed_slice(), change));
        });
        (total_count, changes)
    };
    let rows = DiffRows {
        truncated: remain(0, changes.len(), total_count),
        total_count,
        apart: found.apart,
        changes,
        whole,
    };
    (rows, totals)
}

/// What the walk has found so far.
struct Found<'l> {
    /// With a limit, the changes ranked first so far, largest first.
    best: Best<i128, Change>,
    /// With no limit, every change, in the order found, each with a path
    /// still empty: all of them are listed, and hold nothing to rank them.
    every: Option<Vec<(Box<[u8]>, Change)>>,
    totals: DiffTotals,
    /// Whether a name the walk read is empty or holds a `/`, which only a
    /// damaged scan's are: then a removed entry's path may not be its
    /// parent's in the new scan and its name, and changes of one size are
    /// placed by their paths spelled whole.
    odd: bool,
    /// What each scan did not read beside its entries' word: the old's,
    /// the new's.
    left_out: (&'l LeftOut, &'l LeftOut),
    /// What it counted apart.
    apart: Apart,
}

/// The changes `diff` ranks, as changes of one size are placed by their
/// paths. With the two scans' roots one path, each change is placed in
/// the new scan, a removed entry by its name below the new scan's
/// directory at its parent's path; with two roots, each in its own scan,
/// and a removed entry against another by the roots where they differ.
struct Changes<'a, O: TreeView + ?Sized, N: TreeView + ?Sized> {
    old: &'a O,
    new: &'a N,
    whole: bool,
    odd: bool,
    old_paths: RefCell<Speller>,
    new_paths: RefCell<Speller>,
}

/// The new scan's tree, and the old one's.
const NEW: u8 = 0;
const OLD: u8 = 1;

impl<O: TreeView + ?Sized, N: TreeView + ?Sized> Places for Changes<'_, O, N> {
    type Row = Change;
    type Path = Vec<u8>;

    fn place(&self, change: &Change) -> Place {
        match (change.what, self.whole) {
            (What::Removed, false) => Place::Leaf {
                tree: NEW,
                under: change.under,
            },
            (What::Removed, true) => Place::Node {
                tree: OLD,
                id: change.id,
            },
            _ => Place::Node {
                tree: NEW,
                id: change.id,
            },
        }
    }

    fn decide(&self, a: &Change, b: &Change) -> Decided {
        if self.odd {
            return Decided::Spell;
        }
        let removed = (a.what == What::Removed, b.what == What::Removed);
        if !self.whole || removed.0 == removed.1 {
            return Decided::Tree;
        }
        // A path of each scan: each starts with its root's, which may
        // differ before either ends.
        let old_root = self.old.root_path().as_os_str().as_bytes();
        let new_root = self.new.root_path().as_os_str().as_bytes();
        let (a_root, b_root) = if removed.0 {
            (old_root, new_root)
        } else {
            (new_root, old_root)
        };
        let n = a_root.len().min(b_root.len());
        match a_root.get(..n).cmp(&b_root.get(..n)) {
            Ordering::Equal => Decided::Spell,
            order => Decided::Order(order),
        }
    }

    fn node(&self, tree: u8, id: u32) -> Node {
        if tree == OLD {
            self.old.node(id)
        } else {
            self.new.node(id)
        }
    }

    fn name(&self, tree: u8, id: u32) -> Cow<'_, [u8]> {
        if tree == OLD {
            self.old.name(id)
        } else {
            self.new.name(id)
        }
    }

    fn leaf_name(&self, change: &Change) -> Cow<'_, [u8]> {
        self.old.name(change.id)
    }

    /// A change's path, of its entry of the old scan (`removed`) or the
    /// new.
    fn spell(&self, change: &Change) -> Vec<u8> {
        let (rel, root) = if change.what == What::Removed {
            (
                self.old_paths.borrow_mut().spell(self.old, change.id),
                self.old.root_path(),
            )
        } else {
            (
                self.new_paths.borrow_mut().spell(self.new, change.id),
                self.new.root_path(),
            )
        };
        if self.whole { joined(root, &rel) } else { rel }
    }
}

/// The bytes of entry `id` as its parent's total counts them.
fn size_of(view: &(impl TreeView + ?Sized), id: u32, size: SizeKind) -> u64 {
    view.node(id).counted(size)
}

fn signed(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The entries in the subtree of `node`, it included.
fn entries(node: &Node) -> u64 {
    if node.is_dir() {
        node.file_count + node.dir_count
    } else {
        1
    }
}

/// An entry the walk listed: what it reads of its node, from the one read
/// that listed it, so that comparing it and listing its children read it
/// no more.
#[derive(Debug, Clone, Copy)]
struct Listed {
    id: u32,
    kind: Kind,
    /// Its own size in the size compared: a directory's subtree.
    size: u64,
    files_end: u32,
    last_id: u32,
    /// What it adds to its directory's total ([`Node::counted`]).
    counted: u64,
    /// For a directory the scan did not read that says so itself, why: an
    /// automount point it did not mount, or one it could not read.
    unread: Option<Cause>,
}

impl Listed {
    fn new(id: u32, node: &Node, size: SizeKind) -> Listed {
        let unread = if node.automount {
            Some(Cause::Automount)
        } else if node.unreadable {
            Some(Cause::Unreadable)
        } else {
            None
        };
        Listed {
            id,
            kind: node.kind,
            size: node.size(size),
            files_end: node.files_end,
            last_id: node.last_id,
            counted: node.counted(size),
            unread,
        }
    }

    fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }
}

/// Entries by what the walk read of them, and name.
type Named = Vec<(Listed, Vec<u8>)>;

/// How the walk reads one scan's entries: where the view is a saved scan,
/// each entry is read into the index's caches through the statements the
/// walk keeps from one block to the next ([`Held`]) before the view's own
/// read of it, which then finds it there.
struct Reads<'a> {
    index: Option<(&'a Index, u32)>,
    held: Held<'a>,
}

impl<'a> Reads<'a> {
    fn of(view: &'a (impl TreeView + ?Sized)) -> Reads<'a> {
        Reads {
            index: view.as_index(),
            held: Held::default(),
        }
    }

    /// Reads entry `id` of the view, where it is a saved scan's.
    fn load(&mut self, id: u32) {
        if let Some((index, base)) = self.index {
            index.load(base.saturating_add(id), &mut self.held);
        }
    }
}

/// Entry `id` of `view`, which directory `dir`'s ids place among its files
/// (or its subdirectories, when `is_dir`), when it is one: its node read
/// once, and held to the layout as [`super::own_child`] holds it, which
/// records one that is not, and ends the list at a read that failed.
fn child(
    view: &(impl TreeView + ?Sized),
    reads: &mut Reads<'_>,
    (dir, id, is_dir): (u32, u32, bool),
    size: SizeKind,
) -> Option<Listed> {
    reads.load(id);
    let node = view.node(id);
    if super::failed(view) {
        return None;
    }
    let own = view.as_index().is_none() || (node.parent == dir && node.is_dir() == is_dir);
    (own || super::own_child(view, dir, id, is_dir)).then(|| Listed::new(id, &node, size))
}

/// A directory's children, its files and then its subdirectories, with
/// their names, in the order both scans number them. Held to the layout as
/// [`super::children`] holds them, so that the walk reads each entry once:
/// a child that is not `dir`'s, or a last subtree that ends past `dir`'s,
/// is the index's failed read, and the lists end there.
fn children(
    view: &(impl TreeView + ?Sized),
    reads: &mut Reads<'_>,
    dir: &Listed,
    size: SizeKind,
) -> (Named, Named) {
    let mut files = Vec::new();
    for id in super::ids(view, dir.id + 1, dir.files_end) {
        let Some(file) = child(view, reads, (dir.id, id, false), size) else {
            return (files, Vec::new());
        };
        files.push((file, view.name(id).into_owned()));
    }
    // From sibling to sibling through the nodes, whose blocks a walk of the
    // whole tree has read, rather than the index's query per directory.
    let mut dirs = Vec::new();
    let mut next = dir.files_end.checked_add(1);
    while let Some(id) = next.filter(|&id| id <= dir.last_id) {
        let Some(sub) = child(view, reads, (dir.id, id, true), size) else {
            return (files, dirs);
        };
        dirs.push((sub, view.name(id).into_owned()));
        next = sub.last_id.checked_add(1);
    }
    if dir.is_dir() && next != dir.last_id.checked_add(1) {
        super::unfilled(view, dir.id, dir.files_end, dir.last_id);
    }
    (files, dirs)
}

impl Found<'_> {
    /// Notes `change`, of an entry of the old scan (`removed`) or the new,
    /// by the size of the change: its path is spelled once the walk is
    /// done, if it is listed.
    fn push(&mut self, change: Change) {
        if let Some(every) = &mut self.every {
            every.push((Box::default(), change));
            return;
        }
        let seq = self.best.offered();
        self.best.offer(-change.delta().abs(), seq, change);
    }

    /// `id` of `old`, removed from `under` of the new scan, the directory
    /// at its parent's path; a row when `report`.
    fn removed(
        &mut self,
        old: &(impl TreeView + ?Sized),
        (id, under): (u32, u32),
        q: &DiffQuery,
        report: bool,
    ) {
        let node = old.node(id);
        let bytes = size_of(old, id, q.size);
        self.totals.removed_count += entries(&node);
        self.totals.removed_bytes += bytes;
        if report {
            let removed = Change {
                what: What::Removed,
                id,
                under,
                old_bytes: bytes,
                new_bytes: 0,
                whole_dir: node.is_dir(),
                entries: if node.is_dir() { entries(&node) } else { 0 },
            };
            self.push(removed);
        }
    }

    /// `id` of `new`, added; a row when `report`.
    fn added(&mut self, new: &(impl TreeView + ?Sized), id: u32, q: &DiffQuery, report: bool) {
        let node = new.node(id);
        let bytes = size_of(new, id, q.size);
        self.totals.added_count += entries(&node);
        self.totals.added_bytes += bytes;
        if report {
            let added = Change {
                what: What::Added,
                id,
                under: 0,
                old_bytes: 0,
                new_bytes: bytes,
                whole_dir: node.is_dir(),
                entries: if node.is_dir() { entries(&node) } else { 0 },
            };
            self.push(added);
        }
    }

    /// `was` of `old` and `is` of `new`, one name of another kind; a row
    /// when `report`. A file become a directory (or the reverse) is an
    /// entry removed and one added, in the totals; another kind of file,
    /// an entry changed.
    fn kind_changed(
        &mut self,
        (old, was): (&(impl TreeView + ?Sized), u32),
        (new, is): (&(impl TreeView + ?Sized), u32),
        q: &DiffQuery,
        report: bool,
    ) {
        let (old_bytes, new_bytes) = (size_of(old, was, q.size), size_of(new, is, q.size));
        let (was_node, is_node) = (old.node(was), new.node(is));
        if was_node.is_dir() == is_node.is_dir() {
            self.totals.changed_count += 1;
        } else {
            self.totals.removed_count += entries(&was_node);
            self.totals.added_count += entries(&is_node);
            self.totals.removed_bytes += old_bytes;
            self.totals.added_bytes += new_bytes;
        }
        if report {
            let changed = Change {
                what: What::KindChanged,
                id: is,
                under: 0,
                old_bytes,
                new_bytes,
                whole_dir: false,
                entries: 0,
            };
            self.push(changed);
        }
    }

    /// A change of size of `is` of the new scan, from `old_bytes` to
    /// `new_bytes`: `grown` or `shrunk` when it reaches `--min-delta`.
    fn resized(&mut self, is: u32, old_bytes: u64, new_bytes: u64, q: &DiffQuery) {
        if old_bytes.abs_diff(new_bytes) >= q.min_delta {
            let resized = Change {
                what: if new_bytes > old_bytes {
                    What::Grown
                } else {
                    What::Shrunk
                },
                id: is,
                under: 0,
                old_bytes,
                new_bytes,
                whole_dir: false,
                entries: 0,
            };
            self.push(resized);
        }
    }

    /// The row of `done`, a directory compared whole, once the walk below
    /// it is done: its change, less what was counted apart below it.
    fn whole(&mut self, done: &Whole, q: &DiffQuery) {
        let old_apart = self.apart.old_bytes.saturating_sub(done.apart.0);
        let new_apart = self.apart.new_bytes.saturating_sub(done.apart.1);
        let old_bytes = done.was.size.saturating_sub(old_apart);
        let new_bytes = done.is.size.saturating_sub(new_apart);
        self.resized(done.is.id, old_bytes, new_bytes, q);
    }

    /// Whether `was` and `is`, of other kinds, are one entry whose kind an
    /// import's file could not hold: neither a directory, and the import's
    /// the kind its format gives such an entry, against one it cannot hold
    /// ([`Format::stand_in`]). They are then compared by their sizes.
    fn kind_lost(&self, was: &Listed, is: &Listed) -> bool {
        let lost = |format: Option<Format>, kind: Kind, other: Kind| {
            format.is_some_and(|f| f.stand_in() == kind) && !matches!(other, Kind::Dir | Kind::File)
        };
        !was.is_dir()
            && !is.is_dir()
            && (lost(self.left_out.0.format, was.kind, is.kind)
                || lost(self.left_out.1.format, is.kind, was.kind))
    }

    /// Against a `.gpscan`, whose folders hold no bytes of their own: the
    /// bytes `was` of the old scan and `is` of the new take themselves
    /// (their totals less what their children, `olds` and `news`, add),
    /// in the scan the other is an import of, counted apart.
    fn own_bytes(&mut self, (was, is): (&Listed, &Listed), olds: [&Named; 2], news: [&Named; 2]) {
        let own = |dir: &Listed, children: [&Named; 2]| {
            let below: u64 = children
                .into_iter()
                .flatten()
                .map(|(child, _)| child.counted)
                .fold(0, u64::saturating_add);
            dir.size.saturating_sub(below)
        };
        if self.left_out.0.format.is_some_and(|f| !f.holds_own_bytes()) {
            let bytes = own(is, news);
            if bytes > 0 {
                self.apart.add(true, Cause::OwnBytes, (0, bytes));
            }
        }
        if self.left_out.1.format.is_some_and(|f| !f.holds_own_bytes()) {
            let bytes = own(was, olds);
            if bytes > 0 {
                self.apart.add(false, Cause::OwnBytes, (bytes, 0));
            }
        }
    }

    /// Of the names in one scan only (`only`, the old scan's and the
    /// new's), against an import: those the import's file cannot hold,
    /// which the other scan holds, counted apart; and those the import's
    /// format writes as another name, each paired with the import's entry
    /// of that name and its kind, to be compared as one entry. The rest
    /// stay in one scan only.
    fn held(
        &mut self,
        (old, new): (&(impl TreeView + ?Sized), &(impl TreeView + ?Sized)),
        (only_old, only_new): (&mut Named, &mut Named),
        pairs: &mut Vec<(Listed, Listed)>,
        q: &DiffQuery,
    ) {
        if let Some(format) = self.left_out.0.format {
            for (is, was) in respelled(format, only_new, only_old) {
                pairs.push((was, is));
            }
            for bytes in unheld(format, new, only_new, q.size) {
                self.apart.add(true, Cause::NotHeld, (0, bytes));
            }
        }
        if let Some(format) = self.left_out.1.format {
            pairs.extend(respelled(format, only_old, only_new));
            for bytes in unheld(format, old, only_old, q.size) {
                self.apart.add(false, Cause::NotHeld, (bytes, 0));
            }
        }
    }
}

/// The entries of `others` (the names in one scan only) whose names
/// `format`, an import's, writes as other names, each with the entry of
/// `imported` (the names in the import only) of that name and its kind,
/// both taken from their lists.
fn respelled(format: Format, others: &mut Named, imported: &mut Named) -> Vec<(Listed, Listed)> {
    if imported.is_empty() {
        return Vec::new();
    }
    let written: Vec<(usize, Vec<u8>)> = others
        .iter()
        .enumerate()
        .filter_map(|(at, (_, name))| format.spelled(name).map(|name| (at, name)))
        .collect();
    if written.is_empty() {
        return Vec::new();
    }
    // A directory's names are unique in an import, files' and
    // directories' alike.
    let mut by_name: std::collections::HashMap<&[u8], usize> = imported
        .iter()
        .enumerate()
        .map(|(at, (_, name))| (name.as_slice(), at))
        .collect();
    let mut taken = (vec![false; others.len()], vec![false; imported.len()]);
    let mut found = Vec::new();
    for (at, name) in written {
        let other = others[at].0;
        let matched = by_name
            .get(name.as_slice())
            .copied()
            .filter(|&i| imported[i].0.is_dir() == other.is_dir());
        if let Some(i) = matched {
            by_name.remove(name.as_slice());
            taken.0[at] = true;
            taken.1[i] = true;
            found.push((other, imported[i].0));
        }
    }
    drop(by_name);
    // `retain` visits the entries in order.
    let mut gone = taken.0.into_iter();
    others.retain(|_| gone.next() == Some(false));
    let mut gone = taken.1.into_iter();
    imported.retain(|_| gone.next() == Some(false));
    found
}

/// Takes from `only`, the names in `view` only, a scan the other scan is
/// an import of in `format`, those the format cannot hold, and gives the
/// bytes of each as the totals count them.
fn unheld(
    format: Format,
    view: &(impl TreeView + ?Sized),
    only: &mut Named,
    size: SizeKind,
) -> Vec<u64> {
    let mut bytes = Vec::new();
    if !format.leaves_out() {
        return bytes;
    }
    only.retain(|(entry, _)| {
        let node = view.node(entry.id);
        let held = !format.cannot_hold(&node);
        if !held {
            bytes.push(node.counted(size));
        }
        held
    });
    bytes
}

/// The names in one scan only (`only_old`, `only_new`, with their names):
/// those removed, those added, and the names both have as a file in one
/// and a directory in the other.
fn unmatched(mut only_old: Named, mut only_new: Named) -> (Vec<u32>, Vec<u32>, Vec<(u32, u32)>) {
    only_old.sort_by(|a, b| a.1.cmp(&b.1));
    only_new.sort_by(|a, b| a.1.cmp(&b.1));
    let (mut removed, mut added, mut kinds) = (Vec::new(), Vec::new(), Vec::new());
    let (mut at_old, mut at_new) = (0, 0);
    while at_old < only_old.len() || at_new < only_new.len() {
        let order = match (only_old.get(at_old), only_new.get(at_new)) {
            (Some(gone), Some(came)) => gone.1.cmp(&came.1),
            (Some(_), None) => Ordering::Less,
            _ => Ordering::Greater,
        };
        match order {
            Ordering::Less => {
                removed.push(only_old[at_old].0.id);
                at_old += 1;
            }
            Ordering::Greater => {
                added.push(only_new[at_new].0.id);
                at_new += 1;
            }
            Ordering::Equal => {
                kinds.push((only_old[at_old].0.id, only_new[at_new].0.id));
                at_old += 1;
                at_new += 1;
            }
        }
    }
    (removed, added, kinds)
}

/// A directory of each scan at one path, still to compare: how deep,
/// whether its changes are rows (not beneath a directory compared whole),
/// and whether it is compared whole itself, at `--depth`.
struct Open {
    was: Listed,
    is: Listed,
    depth: u32,
    report: bool,
    whole: bool,
}

/// A directory compared whole, at `--depth`, whose row waits for the walk
/// below it, which may count part of it apart: the stack's length below
/// it, the directory in each scan, and the bytes counted apart in each
/// before the walk entered it.
struct Whole {
    below: usize,
    was: Listed,
    is: Listed,
    apart: (u64, u64),
}

/// Walks both trees from their roots.
fn walk(
    old: &(impl TreeView + ?Sized),
    new: &(impl TreeView + ?Sized),
    q: &DiffQuery,
    found: &mut Found<'_>,
) {
    let mut stack: Vec<Open> = Vec::new();
    let (mut old_reads, mut new_reads) = (Reads::of(old), Reads::of(new));
    let roots = (
        Listed::new(0, &old.node(0), q.size),
        Listed::new(0, &new.node(0), q.size),
    );
    pair(old, new, roots, 0, true, q, found, &mut stack);
    let imported = found.left_out.0.format.is_some() || found.left_out.1.format.is_some();
    // Directories compared whole do not nest: one waits at a time.
    let mut waiting: Option<Whole> = None;
    loop {
        // Its subtree is walked once the stack is back to what lay below
        // it.
        if let Some(done) = waiting.take_if(|w| stack.len() <= w.below) {
            found.whole(&done, q);
        }
        let Some(Open {
            was,
            is,
            depth,
            report,
            whole,
        }) = stack.pop()
        else {
            break;
        };
        if whole {
            waiting = Some(Whole {
                below: stack.len(),
                was,
                is,
                apart: (found.apart.old_bytes, found.apart.new_bytes),
            });
        }
        let (old_files, old_dirs) = children(old, &mut old_reads, &was, q.size);
        let (new_files, new_dirs) = children(new, &mut new_reads, &is, q.size);
        if imported {
            found.own_bytes(
                (&was, &is),
                [&old_files, &old_dirs],
                [&new_files, &new_dirs],
            );
        }
        found.odd |= [&old_files, &old_dirs, &new_files, &new_dirs]
            .into_iter()
            .flatten()
            .any(|(_, name)| name.is_empty() || name.contains(&b'/'));
        // Files against files, directories against directories; a name
        // that is a file in one and a directory in the other is found as
        // one of each, and matched after.
        let mut only_old: Named = Vec::new();
        let mut only_new: Named = Vec::new();
        let mut pairs: Vec<(Listed, Listed)> = Vec::new();
        for (olds, news) in [(old_files, new_files), (old_dirs, new_dirs)] {
            merge(olds, news, &mut only_old, &mut only_new, &mut pairs);
        }
        if imported {
            found.held((old, new), (&mut only_old, &mut only_new), &mut pairs, q);
        }
        let (removed, added, kinds) = unmatched(only_old, only_new);
        for (gone, came) in kinds {
            found.kind_changed((old, gone), (new, came), q, report);
        }
        for id in removed {
            found.removed(old, (id, is.id), q, report);
        }
        for id in added {
            found.added(new, id, q, report);
        }
        for ids in pairs {
            pair(old, new, ids, depth + 1, report, q, found, &mut stack);
        }
    }
}

/// Compares `was` of `old` with `is` of `new`, at one path and `depth`: a
/// change of kind; a directory to walk (compared whole as well when it is
/// at `--depth`), or to count apart when one scan read it and the other
/// did not; a file whose own size changed. Once a read of either scan has
/// failed, nothing: the diff fails, and the walk enters no more.
// The walk's state, each piece its own.
#[allow(clippy::too_many_arguments)]
fn pair(
    old: &(impl TreeView + ?Sized),
    new: &(impl TreeView + ?Sized),
    (was, is): (Listed, Listed),
    depth: u32,
    report: bool,
    q: &DiffQuery,
    found: &mut Found<'_>,
    stack: &mut Vec<Open>,
) {
    if super::failed(old) || super::failed(new) {
        return;
    }
    if was.kind != is.kind && !found.kind_lost(&was, &is) {
        found.kind_changed((old, was.id), (new, is.id), q, report);
        return;
    }
    if is.is_dir() {
        // One scan read it and the other did not: what each holds there is
        // counted apart, and nothing below it is compared.
        let unread = (found.left_out.0.dir(&was), found.left_out.1.dir(&is));
        if let (Some(cause), None) | (None, Some(cause)) = unread {
            found
                .apart
                .add(unread.0.is_some(), cause, (was.size, is.size));
            return;
        }
        // At the depth asked, the directory's row holds what changed
        // beneath it, which the walk below still counts; the row waits for
        // that walk ([`Whole`]).
        let whole = q.depth.is_some_and(|d| depth >= d);
        stack.push(Open {
            was,
            is,
            depth,
            report: report && !whole,
            whole: whole && report,
        });
        return;
    }
    // A file by its own size: a charge moved to another link is no change.
    let (ob, nb) = (was.size, is.size);
    if ob == nb {
        return;
    }
    found.totals.changed_count += 1;
    if report {
        found.resized(is.id, ob, nb, q);
    }
}

/// Merges two lists of children sorted by name: the names in `olds` only,
/// in `news` only (with their names), and the pairs.
fn merge(
    olds: Named,
    news: Named,
    only_old: &mut Named,
    only_new: &mut Named,
    pairs: &mut Vec<(Listed, Listed)>,
) {
    let mut olds = olds.into_iter().peekable();
    let mut news = news.into_iter().peekable();
    loop {
        let order = match (olds.peek(), news.peek()) {
            (Some(was), Some(is)) => was.1.cmp(&is.1),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        match order {
            Ordering::Less => only_old.extend(olds.next()),
            Ordering::Greater => only_new.extend(news.next()),
            Ordering::Equal => {
                if let (Some(was), Some(is)) = (olds.next(), news.next()) {
                    pairs.push((was.0, is.0));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
