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

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::os::unix::ffi::OsStrExt;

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

/// [`diff`]'s rows, ranked and not yet built, and the totals.
pub fn diff_rows(
    old: &(impl TreeView + ?Sized),
    new: &(impl TreeView + ?Sized),
    q: &DiffQuery,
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
    };
    if !old.is_empty() && !new.is_empty() {
        walk(old, new, q, &mut found);
    }
    let mut totals = found.totals;
    totals.net_bytes = signed(size_of(new, 0, q.size)) - signed(size_of(old, 0, q.size));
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
        changes,
        whole,
    };
    (rows, totals)
}

/// What the walk has found so far.
struct Found {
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
}

impl Listed {
    fn new(id: u32, node: &Node, size: SizeKind) -> Listed {
        Listed {
            id,
            kind: node.kind,
            size: node.size(size),
            files_end: node.files_end,
            last_id: node.last_id,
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

impl Found {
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

/// A directory of each scan at one path, still to compare: how deep, and
/// whether its changes are rows (not beneath a directory compared whole).
struct Open {
    was: Listed,
    is: Listed,
    depth: u32,
    report: bool,
}

/// Walks both trees from their roots.
fn walk(
    old: &(impl TreeView + ?Sized),
    new: &(impl TreeView + ?Sized),
    q: &DiffQuery,
    found: &mut Found,
) {
    let mut stack: Vec<Open> = Vec::new();
    let (mut old_reads, mut new_reads) = (Reads::of(old), Reads::of(new));
    let roots = (
        Listed::new(0, &old.node(0), q.size),
        Listed::new(0, &new.node(0), q.size),
    );
    pair(old, new, roots, 0, true, q, found, &mut stack);
    while let Some(Open {
        was,
        is,
        depth,
        report,
    }) = stack.pop()
    {
        let (old_files, old_dirs) = children(old, &mut old_reads, &was, q.size);
        let (new_files, new_dirs) = children(new, &mut new_reads, &is, q.size);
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
/// at `--depth`); a file whose own size changed. Once a read of either
/// scan has failed, nothing: the diff fails, and the walk enters no more.
// The walk's state, each piece its own.
#[allow(clippy::too_many_arguments)]
fn pair(
    old: &(impl TreeView + ?Sized),
    new: &(impl TreeView + ?Sized),
    (was, is): (Listed, Listed),
    depth: u32,
    report: bool,
    q: &DiffQuery,
    found: &mut Found,
    stack: &mut Vec<Open>,
) {
    if super::failed(old) || super::failed(new) {
        return;
    }
    if was.kind != is.kind {
        found.kind_changed((old, was.id), (new, is.id), q, report);
        return;
    }
    if is.is_dir() {
        // At the depth asked, the directory's row holds what changed
        // beneath it, which the walk below still counts.
        let whole = q.depth.is_some_and(|d| depth >= d);
        if whole && report {
            found.resized(is.id, was.size, is.size, q);
        }
        stack.push(Open {
            was,
            is,
            depth,
            report: report && !whole,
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
