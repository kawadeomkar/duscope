//! `by-type`: bytes and counts by file class, with each class's largest
//! files.
//!
//! A file's class is that of the outermost directory above it that a
//! directory rule matches (a rule wins over the extension of every file
//! beneath it), else that of its extension in the classes table. A file
//! without an extension is `binaries` when the scan collected its mode and
//! an execute bit is set, `other` otherwise, as is an extension the table
//! does not list; a directory rule matching a directory above the root
//! applies too. A hard-linked file counts once, at the link charged with
//! it; a clone's allocated bytes count at the member charged with them,
//! its apparent bytes and the file itself at each member, as in the
//! totals. Classes sort by `--sort` (size by default; file count; newest
//! file; name), and `other` is always the last row. A class's largest
//! files are ranked by the bytes each counts, then by path, as the other
//! verbs rank their rows.

use std::borrow::Cow;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
#[cfg(test)]
use std::{cmp::Reverse, collections::BinaryHeap};

use crate::CoreError;
use crate::envelope::{ByTypeEntry, Example, name_fields, path_fields};
use crate::index::reader::range::{Ascending, Ids, SPAN, Span, hold_files};
use crate::index::reader::{Placed, dir_ids, name_fits};
use crate::index::writer::LATER_LINK;
use crate::rules::{Class, Classes, ext};

use self::largest::Largest;
use super::ties::{self, Decided, Place, Places};
use super::{Filters, Node, Page, SizeKind, SortKey, TreeView, abs_path, ids, pct, remain};

/// What `by-type` was asked.
#[derive(Debug, Clone)]
pub struct ByTypeQuery<'c> {
    /// The classes table, a user's merged over the vendored one.
    pub classes: &'c Classes,
    /// `--examples`: the largest files listed per class.
    pub examples: usize,
    /// The shared filters, applied to files.
    pub filters: Filters,
    /// `--limit`: the classes listed; `None` lists all.
    pub limit: Option<usize>,
    /// The size classes are ranked and shown by.
    pub size: SizeKind,
    /// `--sort`: by size, file count, newest file or class name.
    pub sort: SortKey,
    /// `-r`: the key reversed; equals keep the legend's order.
    pub reverse: bool,
}

/// What one class adds up to.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Tally {
    allocated: u64,
    apparent: u64,
    files: u64,
    /// The newest file's modification time, Unix nanoseconds.
    newest_mtime_ns: i64,
    /// The largest files: (size, id), bytes counted down, then paths.
    largest: Vec<(u64, u32)>,
}

/// `by-type`'s rows, ranked and not yet built: the classes listed, in
/// order, each with what it adds up to and the ids of its largest files,
/// and what the page says of them. Rows are built one at a time from it
/// ([`ByTypeRows::rows`]), each with its examples, for a writer that
/// streams them, or all at once ([`ByTypeRows::page`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ByTypeRows {
    /// Classes matched before `--limit`.
    pub total_count: u64,
    /// Whether classes remain after these.
    pub truncated: bool,
    /// The classes listed, in order, each with its tally.
    classes: Vec<(Class, Tally)>,
    /// The root's size, which each class's share is of.
    root_total: u64,
    /// The size classes are shown by.
    size: SizeKind,
}

impl ByTypeRows {
    /// How many rows there are.
    pub fn len(&self) -> usize {
        self.classes.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }

    /// The row at `at`, counted from 0, its examples read from `view`.
    pub fn row(&self, view: &(impl TreeView + ?Sized), at: usize) -> ByTypeEntry {
        let (class, tally) = &self.classes[at];
        let size = match self.size {
            SizeKind::Allocated => tally.allocated,
            SizeKind::Apparent => tally.apparent,
        };
        ByTypeEntry {
            class: class.as_str(),
            allocated_bytes: tally.allocated,
            apparent_bytes: tally.apparent,
            pct_of_root: pct(size, self.root_total),
            file_count: tally.files,
            largest: tally
                .largest
                .iter()
                .map(|&(_, id)| {
                    let node = view.node(id);
                    let (name, name_raw) = name_fields(&view.name(id));
                    let (path, path_raw) = path_fields(&abs_path(view, id));
                    Example {
                        path,
                        name,
                        name_raw,
                        allocated_bytes: node.allocated,
                        apparent_bytes: node.apparent,
                        path_raw,
                    }
                })
                .collect(),
        }
    }

    /// The rows in order, each built as it is read.
    pub fn rows<'a, V: TreeView + ?Sized>(
        &'a self,
        view: &'a V,
    ) -> impl Iterator<Item = ByTypeEntry> + 'a {
        (0..self.classes.len()).map(move |at| self.row(view, at))
    }

    /// The page: every row built.
    pub fn page(self, view: &(impl TreeView + ?Sized)) -> Page<ByTypeEntry> {
        Page {
            entries: self.rows(view).collect(),
            total_count: self.total_count,
            next: None,
            truncated: self.truncated,
        }
    }
}

/// The file classes under the root of `view`.
pub fn by_type(view: &(impl TreeView + ?Sized), q: &ByTypeQuery<'_>) -> Page<ByTypeEntry> {
    by_type_rows(view, q).page(view)
}

/// [`by_type`]'s rows, ranked and not yet built.
pub fn by_type_rows(view: &(impl TreeView + ?Sized), q: &ByTypeQuery<'_>) -> ByTypeRows {
    if view.is_empty() {
        return ByTypeRows {
            total_count: 0,
            truncated: false,
            classes: Vec::new(),
            root_total: 0,
            size: q.size,
        };
    }
    let root = view.node(0);
    let mut tallies = from_index(view, q).unwrap_or_else(|| tally(view, q));
    let root_total = root.size(q.size);
    let mut classes: Vec<Class> = Class::ALL
        .into_iter()
        .filter(|&class| tallies[index(class)].files > 0)
        .collect();
    let size_of = |class: Class| match q.size {
        SizeKind::Allocated => tallies[index(class)].allocated,
        SizeKind::Apparent => tallies[index(class)].apparent,
    };
    // By the key, `other` last; legend order among equals (the sort is
    // stable and the classes start in that order).
    let key = |class: Class| {
        let tally = &tallies[index(class)];
        let value = match q.sort {
            SortKey::Size => -i128::from(size_of(class)),
            SortKey::Count => -i128::from(tally.files),
            SortKey::Mtime => -i128::from(tally.newest_mtime_ns),
            SortKey::Path => 0,
        };
        if q.reverse { -value } else { value }
    };
    classes.sort_by(|&a, &b| {
        let by_name = match (q.sort, q.reverse) {
            (SortKey::Path, false) => a.as_str().cmp(b.as_str()),
            (SortKey::Path, true) => b.as_str().cmp(a.as_str()),
            _ => std::cmp::Ordering::Equal,
        };
        (a == Class::Other)
            .cmp(&(b == Class::Other))
            .then(key(a).cmp(&key(b)))
            .then(by_name)
    });
    let total_count = classes.len() as u64;
    if let Some(limit) = q.limit {
        classes.truncate(limit);
    }
    let classes: Vec<(Class, Tally)> = classes
        .into_iter()
        .map(|class| (class, std::mem::take(&mut tallies[index(class)])))
        .collect();
    ByTypeRows {
        truncated: remain(0, classes.len(), total_count),
        total_count,
        classes,
        root_total,
        size: q.size,
    }
}

/// The names of the directories above `root`, outermost first, which the
/// directory rules match with the names below them; and the class a rule
/// gives a directory among them, the outermost's, which everything under
/// the root then takes.
pub fn root_dirs<'p>(classes: &Classes, root: &'p Path) -> (Vec<&'p [u8]>, Option<Class>) {
    let mut components: Vec<&[u8]> = root
        .as_os_str()
        .as_bytes()
        .split(|&b| b == b'/')
        .filter(|c| !c.is_empty())
        .collect();
    components.pop();
    let class = (1..=components.len()).find_map(|end| classes.of_dir(&components[..end]));
    (components, class)
}

/// Calls `each` with every entry under the root of `view`, in pre-order,
/// and its class: a directory's is that of the outermost directory rule
/// above or at it, the directories above the root included (`other` when
/// none matches); a file's is that rule's, else its extension's in the
/// table, else `binaries` for a file without an extension whose mode has
/// an execute bit, else `other`. `by-type` tallies these classes and the
/// treemap colours its tiles with them, so the legend and the tiles agree.
pub fn classify(
    view: &(impl TreeView + ?Sized),
    classes: &Classes,
    mut each: impl FnMut(&Node, Class),
) {
    if view.is_empty() {
        return;
    }
    let root = view.node(0);
    // The directory rules match a directory's last path components, the
    // root's own included.
    let (above_root, above) = root_dirs(classes, view.root_path());
    let mut components: Vec<Cow<'_, [u8]>> = above_root.into_iter().map(Cow::Borrowed).collect();
    // The directories open above the current id: (last id, its class).
    let mut open: Vec<(u32, Option<Class>)> = vec![(u32::MAX, above)];
    for id in ids(view, 0, root.last_id) {
        let node = view.node(id);
        while open.last().is_some_and(|&(last, _)| id > last) {
            open.pop();
            components.pop();
        }
        let inherited = open.last().and_then(|&(_, class)| class);
        if node.is_dir() {
            components.push(view.name(id));
            let class = inherited.or_else(|| classes.of_dir(&components));
            open.push((node.last_id, class));
            each(&node, class.unwrap_or(Class::Other));
            continue;
        }
        let class = inherited
            .unwrap_or_else(|| file_class(classes, &ext(&view.name(id)), executable(node.mode)));
        each(&node, class);
    }
}

/// The execute bits of a mode: the owner's, the group's and the others'.
const EXECUTE: u32 = 0o111;

/// Whether a file of mode `mode` has an execute bit; `false` when the scan
/// did not collect its mode.
fn executable(mode: Option<u32>) -> bool {
    mode.is_some_and(|mode| mode & EXECUTE != 0)
}

/// The class of a file no directory rule covers, by its extension
/// `suffix`: the table's; for a file without one, `binaries` when it is
/// `executable`; else `other`.
fn file_class(classes: &Classes, suffix: &str, executable: bool) -> Class {
    if suffix.is_empty() {
        if executable {
            Class::Binaries
        } else {
            Class::Other
        }
    } else {
        classes.of_ext(suffix).unwrap_or(Class::Other)
    }
}

/// Each class's files under the root, by [`index`].
fn tally(view: &(impl TreeView + ?Sized), q: &ByTypeQuery<'_>) -> Vec<Tally> {
    let mut tallies: Vec<Tally> = vec![Tally::default(); Class::ALL.len()];
    let mut kept = kept_by_class(q.examples);
    classify(view, q.classes, |node, class| {
        if node.is_dir() || node.linked_away || !q.filters.keeps(view, node, q.size) {
            return;
        }
        let id = node.id;
        let tally = &mut tallies[index(class)];
        // Summed as the roll-up sums a directory's sizes: past 2^64 - 1 a
        // sum stays there.
        tally.allocated = tally
            .allocated
            .saturating_add(node.counted(SizeKind::Allocated));
        tally.apparent = tally
            .apparent
            .saturating_add(node.counted(SizeKind::Apparent));
        tally.newest_mtime_ns = if tally.files == 0 {
            node.mtime_ns
        } else {
            tally.newest_mtime_ns.max(node.mtime_ns)
        };
        tally.files += 1;
        kept[index(class)].offer(view, node.counted(q.size), id);
    });
    list(view, kept, &mut tallies);
    tallies
}

/// Each class's largest files, by [`index`], none read yet: `examples` of
/// each.
fn kept_by_class(examples: usize) -> Vec<Largest> {
    Class::ALL.map(|_| Largest::new(examples)).into()
}

/// Sets each class's largest files, in order, from what `kept` kept of
/// the files of `view` (by [`index`]): bytes counted down, then paths.
fn list(view: &(impl TreeView + ?Sized), kept: Vec<Largest>, tallies: &mut [Tally]) {
    for (tally, kept) in tallies.iter_mut().zip(kept) {
        tally.largest = kept.into_rows(view);
    }
}

/// The files a class keeps among its largest, each with the bytes it
/// counts, placed among those of its size by its id's path.
struct Examples<'a, V: TreeView + ?Sized>(ties::Ids<'a, V>);

impl<V: TreeView + ?Sized> Places for Examples<'_, V> {
    type Row = (u32, u64);
    type Path = Vec<u8>;

    fn place(&self, (id, _): &(u32, u64)) -> Place {
        self.0.place(id)
    }

    fn decide(&self, (a, _): &(u32, u64), (b, _): &(u32, u64)) -> Decided {
        self.0.decide(a, b)
    }

    fn node(&self, tree: u8, id: u32) -> Node {
        self.0.node(tree, id)
    }

    fn name(&self, tree: u8, id: u32) -> Cow<'_, [u8]> {
        self.0.name(tree, id)
    }

    fn leaf_name(&self, (id, _): &(u32, u64)) -> Cow<'_, [u8]> {
        self.0.leaf_name(id)
    }

    fn spell(&self, (id, _): &(u32, u64)) -> Vec<u8> {
        self.0.spell(id)
    }

    fn top(&self, tree: u8) -> u32 {
        self.0.top(tree)
    }
}

/// A class's largest files while its files are read, ranked bytes counted
/// down, then ids up, as `(Reverse(size), id)` rises: the top of the heap is
/// the least of them, the one a larger file takes the place of. `by-type`
/// ranks ties by path ([`Largest`]); a test still holds this heap to the
/// sorted list it replaced.
#[cfg(test)]
type Kept = BinaryHeap<(Reverse<u64>, u32)>;

/// Keeps file `id`, counting `size`, among a class's `examples` largest
/// (`kept`), in time logarithmic in `examples`: a file that ranks among
/// them replaces the least, where a sorted list would move every file
/// after it.
#[cfg(test)]
fn keep_largest(kept: &mut Kept, examples: usize, size: u64, id: u32) {
    if examples == 0 {
        return;
    }
    let file = (Reverse(size), id);
    if kept.len() < examples {
        kept.push(file);
    } else if let Some(mut least) = kept.peek_mut()
        && file < *least
    {
        *least = file;
    }
}

/// The files `kept` holds, largest first: bytes counted down, then ids up.
#[cfg(test)]
fn largest_first(kept: Kept) -> Vec<(u64, u32)> {
    kept.into_sorted_vec()
        .into_iter()
        .map(|(Reverse(size), id)| (size, id))
        .collect()
}

/// The tallies of a saved scan read without a filter, from its own tables.
/// For the whole scan: `type_stats` for each extension's files; on a scan
/// with modes, one read of `files` for those without an extension and with
/// an execute bit, whose tallies move from `other` to `binaries`; the
/// outermost directories a directory rule matches, read from `dirs` in
/// pre-order as [`classify`] reads them, their files' tallies, by
/// extension and execute bit, moved to the rule's class; and each class's
/// largest files from one pass down `files_allocated` (over `files` in that
/// order, on a file without it), ranked as the walk ranks them (allocated
/// bytes down, then paths). For a subtree, whose ids are one range: the
/// rules' directories from that range of `dirs`, and everything else from
/// one pass over that range of `files` ([`subtree_tallies`]). Whether the
/// rows hold modes is the scan's to say ([`Index::holds_modes`]): a basic
/// scan's are NULL, and an import's are what its file gave.
///
/// `None` where the walk is needed: a filter, `--sort mtime` (the newest
/// file is not in the tables), apparent sizes, sizes whose sums pass
/// 2^63 - 1 (an SQL sum stops there, and the tables' columns read negative
/// past it), which the walk adds up as the roll-up does, or, for the whole
/// scan, a pass that does not find the files the tallies count
/// ([`largest_by_class`]).
///
/// [`Index::holds_modes`]: crate::index::Index::holds_modes
fn from_index(view: &(impl TreeView + ?Sized), q: &ByTypeQuery<'_>) -> Option<Vec<Tally>> {
    let (saved, base) = view.as_index()?;
    // Its ranges of ids, and the walk's, held to the layout first: past a
    // failed read, no file is counted.
    saved.hold_subtree(base);
    if saved.failed() {
        return Some(vec![Tally::default(); Class::ALL.len()]);
    }
    if !q.filters.is_empty() || q.sort == SortKey::Mtime || q.size != SizeKind::Allocated {
        return None;
    }
    let modes = saved.holds_modes();
    let read = || -> rusqlite::Result<Option<Vec<Tally>>> {
        let db = saved.db();
        let class_of =
            |suffix: &str, executable: bool| file_class(q.classes, suffix, modes && executable);
        let (ranges, dirs) = rule_ranges(view, q.classes)?;
        if base != 0 {
            let last = view.node(0).last_id;
            return subtree_tallies(view, saved, (base, last), &ranges, dirs, q, class_of)
                .map(Some);
        }
        let (_, above) = root_dirs(q.classes, view.root_path());
        let mut tallies: Vec<Tally> = vec![Tally::default(); Class::ALL.len()];
        let mut add = |class: Class, files: i64, allocated: i64, apparent: i64, sign: i64| {
            let tally = &mut tallies[index(class)];
            let apply = |total: &mut u64, n: i64| {
                *total = total.saturating_add_signed(sign.saturating_mul(n));
            };
            apply(&mut tally.files, files);
            apply(&mut tally.allocated, allocated);
            apply(&mut tally.apparent, apparent);
        };
        // Counted as `type_stats` counts: a later link not at all, a
        // clone's bytes on disk at the member charged with them.
        let counts = format!(
            "SUM(flags & {LATER_LINK} = 0), \
             SUM(CASE WHEN flags & {LATER_LINK} = 0 AND charged THEN allocated ELSE 0 END), \
             SUM(CASE WHEN flags & {LATER_LINK} = 0 THEN apparent ELSE 0 END)"
        );
        // Every sum below adds the sizes of files that `type_stats` counts:
        // when its columns add up within 2^63 - 1, none of them can pass it.
        // One pass over the table adds each row as it is read, and holds no
        // row past it: its sizes' running sums, in 128 bits, say after the
        // last whether they stay within, and its keys are held to rise
        // ([`Ascending`]), so a b-tree whose pages lead back to a row it
        // gave fails at that row, however many times they would give it.
        let mut stmt = db.prepare("SELECT rowid, ext, n, allocated, apparent FROM type_stats")?;
        let mut rows = stmt.query([])?;
        let mut keys = Ascending::new("type_stats");
        let (mut sums, mut negative) = ([0_i128; 2], false);
        while let Some(row) = rows.next()? {
            keys.hold(row.get::<_, i64>(0)?)?;
            let (files, allocated, apparent) = (row.get(2)?, row.get(3)?, row.get(4)?);
            for (total, n) in sums.iter_mut().zip([allocated, apparent]) {
                *total = total.saturating_add(i128::from(n));
                negative |= n < 0;
            }
            if above.is_none() {
                let suffix = row.get_ref(1)?.as_str()?;
                add(class_of(suffix, false), files, allocated, apparent, 1);
            }
        }
        if negative || sums.iter().any(|&total| total > i128::from(i64::MAX)) {
            return Ok(None);
        }
        if above.is_none() {
            // `type_stats` is keyed by extension alone, so it counts a
            // file without one as `other`, though an execute bit makes it
            // `binaries`.
            if modes {
                let (files, allocated, apparent) = db.query_row(
                    &format!("SELECT {counts} FROM files WHERE ext = '' AND mode & {EXECUTE} != 0"),
                    [],
                    |row| {
                        let n = |i| row.get::<_, Option<i64>>(i).map(Option::unwrap_or_default);
                        Ok((n(0)?, n(1)?, n(2)?))
                    },
                )?;
                add(Class::Other, files, allocated, apparent, -1);
                add(Class::Binaries, files, allocated, apparent, 1);
            }
        }
        let mut stmt = db.prepare(&format!(
            "SELECT ext, ext = '' AND mode & {EXECUTE} != 0, {counts}, {SPAN} \
             FROM files WHERE id BETWEEN ?1 AND ?2 GROUP BY 1, 2"
        ))?;
        for &(first, last, class) in &ranges {
            for (suffix, executable, [files, allocated, apparent]) in
                range_counts(saved, &mut stmt, first, last)?
            {
                let from = class_of(&suffix, executable);
                if above.is_none() {
                    add(from, files, allocated, apparent, -1);
                }
                add(class, files, allocated, apparent, 1);
            }
        }
        if q.examples == 0 {
            return Ok(Some(tallies));
        }
        let class_at = |id: u32, suffix: &str, executable: bool| {
            rule_class(&ranges, id).unwrap_or_else(|| class_of(suffix, executable))
        };
        let settled = largest_by_class(view, saved, q.examples, &mut tallies, class_at)?;
        Ok(settled.then_some(tallies))
    };
    read().unwrap_or_else(|e| {
        saved.record(&CoreError::IndexCorrupt {
            file: saved.file().display().to_string(),
            message: e.to_string(),
            budget_cut: false,
        });
        None
    })
}

/// The files of the rule range `first..=last` of a whole scan's ids, by
/// extension and whether one without an extension has an execute bit, each
/// with the files, allocated and apparent bytes `type_stats` counts, as
/// `stmt` adds them up. It also takes the figures of the ids it read
/// ([`Span`]), held to the range's ([`hold_files`]): a read that a damaged
/// page ends early fails, and never counts part of the range.
fn range_counts(
    saved: &crate::index::Index,
    stmt: &mut rusqlite::Statement<'_>,
    first: u32,
    last: u32,
) -> rusqlite::Result<Vec<(String, bool, [i64; 3])>> {
    let mut rows = stmt.query([first, last])?;
    let (mut groups, mut span) = (Vec::new(), Span::default());
    while let Some(row) = rows.next()? {
        let executable = row.get::<_, Option<bool>>(1)?.unwrap_or(false);
        groups.push((
            row.get(0)?,
            executable,
            [row.get(2)?, row.get(3)?, row.get(4)?],
        ));
        span = span.and(Span::of(row, 5)?);
    }
    hold_files(saved, first, last, span, None)?;
    Ok(groups)
}

/// The tallies of the subtree at id `base` of a saved scan, `last` ids
/// long, from one pass over its files in id order: each one's class that
/// of the rule range (in the subtree's ids) holding it, else `class_of` its
/// extension and execute bit, counted as the walk counts it (a later link
/// not at all, allocated bytes only where charged) and ranked among its
/// class's largest as the walk ranks it, by the paths of `view`, the
/// subtree's. The pass takes the figures of the
/// ids it read ([`Span`]), held with `dirs`, those of the subtree's
/// directories where [`rule_ranges`] read them, to the subtree's
/// ([`hold_files`]): a read that a damaged page ends early fails.
fn subtree_tallies(
    view: &(impl TreeView + ?Sized),
    saved: &crate::index::Index,
    (base, last): (u32, u32),
    ranges: &[(u32, u32, Class)],
    dirs: Option<Span>,
    q: &ByTypeQuery<'_>,
    class_of: impl Fn(&str, bool) -> Class,
) -> rusqlite::Result<Vec<Tally>> {
    let mut tallies: Vec<Tally> = vec![Tally::default(); Class::ALL.len()];
    let mut kept = kept_by_class(q.examples);
    // The pass reads every file of the subtree, and a basic scan's modes
    // are NULL: only a scan with modes selects them.
    let modes = saved.holds_modes();
    let mode = if modes { ", mode" } else { "" };
    let mut stmt = saved.db().prepare(&format!(
        "SELECT id, ext, flags & {LATER_LINK}, charged, allocated, apparent{mode} FROM files \
         WHERE id BETWEEN ?1 AND ?2 ORDER BY id"
    ))?;
    let end = base.saturating_add(last);
    let mut rows = stmt.query([base, end])?;
    let mut span = Span::default();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        span.add(id);
        if row.get::<_, i64>(2)? != 0 {
            continue;
        }
        let id = u32::try_from(id)
            .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, id))?
            .saturating_sub(base);
        let class = match rule_class(ranges, id) {
            Some(class) => class,
            None => class_of(row.get_ref(1)?.as_str()?, modes && executable(row.get(6)?)),
        };
        let allocated = if row.get::<_, bool>(3)? {
            unsigned(row.get(4)?)
        } else {
            0
        };
        let tally = &mut tallies[index(class)];
        tally.files += 1;
        tally.allocated = tally.allocated.saturating_add(allocated);
        tally.apparent = tally.apparent.saturating_add(unsigned(row.get(5)?));
        kept[index(class)].offer(view, allocated, id);
    }
    hold_files(saved, base, end, span, dirs)?;
    list(view, kept, &mut tallies);
    Ok(tallies)
}

/// The class of the rule range, of [`rule_ranges`], that holds `id`.
fn rule_class(ranges: &[(u32, u32, Class)], id: u32) -> Option<Class> {
    let at = ranges.partition_point(|&(first, _, _)| first <= id);
    match ranges.get(at.checked_sub(1)?) {
        Some(&(_, last, class)) if id <= last => Some(class),
        _ => None,
    }
}

/// Each class's `examples` largest files, ranked as the walk ranks them:
/// bytes counted, down, then paths ([`Largest`]). The files charged with
/// their bytes come from one pass down `files_allocated` (on a file without
/// that index, `Index::size_index`, a pass over `files` sorted in the same
/// order: the same files, only more slowly) that stops once every class is
/// settled: it has every charged file it counts, or `examples` of them and
/// no file to come ties with the least. None does once the pass has passed
/// the least one's size, nor once the class has fewer bytes left than that:
/// the bytes a class counts are those of its charged files, each once,
/// which are the files the pass offers, so what it has not offered adds up
/// to what is left. Once every class not settled has its `examples`, the
/// rest of the files of that size are read only where one may rank among
/// them ([`rest_of_size`]). The files that count no bytes though they count
/// (an uncharged clone member, a file of `shared_members`) are offered
/// after them, at no bytes. `class_at` gives a file's class from its id,
/// extension and execute bit; the ids are those of `view`, the whole scan.
/// `false` when the pass did not find what the tallies count (the walk
/// decides).
fn largest_by_class(
    view: &(impl TreeView + ?Sized),
    saved: &crate::index::Index,
    examples: usize,
    tallies: &mut [Tally],
    class_at: impl Fn(u32, &str, bool) -> Class,
) -> rusqlite::Result<bool> {
    let db = saved.db();
    // Each class's uncharged files, by id.
    let mut uncharged: Vec<Vec<u32>> = vec![Vec::new(); tallies.len()];
    // CROSS JOIN keeps `shared_members` the outer table: without statistics
    // SQLite would read every file to have them in id order.
    let mut stmt = db.prepare(&format!(
        "SELECT s.id, f.ext, f.mode FROM shared_members AS s \
         CROSS JOIN files AS f ON f.id = s.id \
         WHERE NOT f.charged AND f.flags & {LATER_LINK} = 0 ORDER BY s.id"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: u32 = row.get(0)?;
        let suffix: String = row.get(1)?;
        uncharged[index(class_at(id, &suffix, executable(row.get(2)?)))].push(id);
    }
    let examples_n = u64::try_from(examples).unwrap_or(u64::MAX);
    // Each class's charged files, and how many of them the pass offered.
    let charged: Vec<u64> = tallies
        .iter()
        .zip(&uncharged)
        .map(|(t, u)| t.files.saturating_sub(u.len() as u64))
        .collect();
    let mut offered: Vec<u64> = vec![0; tallies.len()];
    // The bytes of each class's charged files that it did not.
    let mut left: Vec<u64> = tallies.iter().map(|t| t.allocated).collect();
    let mut settled: Vec<bool> = charged.iter().map(|&n| n == 0).collect();
    let mut open = settled.iter().filter(|&&done| !done).count();
    // The classes that hold `examples` files and wait for a smaller one,
    // each with the size of its least.
    let mut waiting: Vec<(usize, u64)> = Vec::new();
    let mut kept = kept_by_class(examples);
    let indexed = if saved.size_index() {
        "INDEXED BY files_allocated"
    } else {
        "NOT INDEXED"
    };
    let mut stmt = db.prepare(&format!(
        "SELECT id, allocated, ext, mode FROM files {indexed} \
         WHERE charged AND flags & {LATER_LINK} = 0 ORDER BY allocated DESC, id"
    ))?;
    let mut rows = stmt.query([])?;
    while open > 0
        && let Some(row) = rows.next()?
    {
        #[cfg(test)]
        tests::row_read();
        let id: u32 = row.get(0)?;
        let size = unsigned(row.get(1)?);
        // A class whose least is larger has every file that could tie.
        waiting.retain(|&(at, least)| {
            let done = least > size;
            if done {
                settled[at] = true;
                open -= 1;
            }
            !done
        });
        let suffix: String = row.get(2)?;
        let at = index(class_at(id, &suffix, executable(row.get(3)?)));
        if settled[at] {
            continue;
        }
        kept[at].offer(view, size, id);
        offered[at] += 1;
        left[at] = left[at].saturating_sub(size);
        // How many files of `size` bytes, the size of each waiting class's
        // least, a class can have to come.
        let to_come = |at: usize| {
            let files = charged[at] - offered[at];
            left[at].checked_div(size).map_or(files, |n| n.min(files))
        };
        if offered[at] >= charged[at] || (offered[at] >= examples_n && to_come(at) == 0) {
            settled[at] = true;
            open -= 1;
            waiting.retain(|&(class, _)| class != at);
        } else if offered[at] == examples_n {
            waiting.push((at, size));
        }
        if open > 0 && waiting.len() == open {
            let waiting = waiting.iter().map(|&(at, _)| (at, to_come(at))).collect();
            rest_of_size(view, saved, (row.get(1)?, id), waiting, &mut kept, class_at)?;
            break;
        }
    }
    if offered
        .iter()
        .zip(&charged)
        .any(|(&offered, &charged)| offered < charged.min(examples_n))
    {
        return Ok(false);
    }
    for (kept, uncharged) in kept.iter_mut().zip(uncharged) {
        for id in uncharged {
            kept.offer(view, 0, id);
        }
    }
    list(view, kept, tallies);
    Ok(true)
}

/// Offers the charged files of `allocated` bytes past id `after` to the
/// largest files `kept` holds of the classes `waiting`, each with how many
/// of them it can have: each keeps as many as it lists, and the least of
/// them count as many bytes. The files are read in id order, until no class
/// can have another, and where each class's rank before all those of a
/// range of ids ([`Largest::passed`]), the read goes on past it: a seek on
/// the size index (on a file without it, a pass over `files` from there).
///
/// The step budget holds each seek, a statement, and not how many there
/// are; the ids do. Every row is held to lie past `after` and past every
/// row before it, those of earlier seeks too ([`Ascending`]), so a seek
/// ends the read or gives a row past all of them, wherever a damaged index
/// has its entries, and there are no more seeks than ids. Nor does a row of
/// the range just passed over, past the last one read, start a loop: the
/// range it is in ends where it did, the same seek follows, and the row
/// comes again and fails.
fn rest_of_size(
    view: &(impl TreeView + ?Sized),
    saved: &crate::index::Index,
    (allocated, mut after): (i64, u32),
    mut waiting: Vec<(usize, u64)>,
    kept: &mut [Largest],
    class_at: impl Fn(u32, &str, bool) -> Class,
) -> rusqlite::Result<()> {
    let size = unsigned(allocated);
    for &(at, _) in &waiting {
        kept[at].settle(view);
    }
    let indexed = if saved.size_index() {
        "INDEXED BY files_allocated"
    } else {
        "NOT INDEXED"
    };
    let mut stmt = saved.db().prepare(&format!(
        "SELECT id, ext, mode FROM files {indexed} \
         WHERE allocated = ?1 AND id > ?2 AND charged AND flags & {LATER_LINK} = 0 ORDER BY id"
    ))?;
    let mut keys = Ascending::new("files");
    keys.hold(after)?;
    loop {
        let mut rows = stmt.query(rusqlite::params![allocated, after])?;
        let passed = loop {
            let Some(row) = rows.next()? else {
                return Ok(());
            };
            #[cfg(test)]
            tests::row_read();
            let id: u32 = row.get(0)?;
            keys.hold(id)?;
            // The range from `id` on that no class waits for.
            let passed = waiting.iter().try_fold(u32::MAX, |passed, &(at, _)| {
                Some(passed.min(kept[at].passed(view, size, id)?))
            });
            if let Some(last) = passed {
                break last;
            }
            let suffix: String = row.get(1)?;
            let at = index(class_at(id, &suffix, executable(row.get(2)?)));
            let Some(place) = waiting.iter().position(|&(class, _)| class == at) else {
                continue;
            };
            kept[at].offer(view, size, id);
            waiting[place].1 -= 1;
            if waiting[place].1 == 0 {
                waiting.swap_remove(place);
                if waiting.is_empty() {
                    return Ok(());
                }
            }
        };
        after = passed;
    }
}

/// A range of ids a directory rule's class takes: (first id, last id,
/// class).
type RuleRange = (u32, u32, Class);

/// The outermost directories under the root of a saved scan's view that a
/// directory rule matches, as (first id, last id, class) in the view's ids,
/// in id order, read from the view's range of `dirs` in pre-order as
/// [`classify`] reads the tree, each row held to where the rows before it
/// place it and every directory's id held where the one before puts it
/// ([`Ids::dirs_only`]), so that a read a damaged page ends early fails; a
/// rule matching a directory above the root covers everything. With them,
/// the figures of the directories' ids the read gave ([`Span`]), where it
/// read the view's: not for a rule above the root, which reads none.
fn rule_ranges(
    view: &(impl TreeView + ?Sized),
    classes: &Classes,
) -> rusqlite::Result<(Vec<RuleRange>, Option<Span>)> {
    let (above_root, above) = root_dirs(classes, view.root_path());
    let view_last = view.node(0).last_id;
    if let Some(class) = above {
        return Ok((vec![(0, view_last, class)], None));
    }
    let Some((saved, base)) = view.as_index() else {
        return Ok((Vec::new(), None));
    };
    let mut ranges = Vec::new();
    // The path's components: those above the root, then the open
    // directories' names. Only the first `above_root.len() + open.len()`
    // are the path; the buffers past them are kept for the next names.
    let mut components: Vec<Vec<u8>> = above_root.iter().map(|c| c.to_vec()).collect();
    let mut open: Vec<u32> = Vec::new();
    let mut stmt = saved.db().prepare(
        "SELECT id, last_id, name, parent_id, files_end FROM dirs \
         WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
    )?;
    let mut rows = stmt.query([base, base.saturating_add(view_last)])?;
    let mut inside: Option<u32> = None;
    // Each row held to its parent: one that a directory's `last_id` takes
    // in but that is not under it would make its files the directory's.
    // The view of a file has no directory to hold.
    let mut ids = if view.node(0).is_dir() {
        Some(Ids::dirs_only(saved, base, base.saturating_add(view_last))?)
    } else {
        None
    };
    let mut span = Span::default();
    while let Some(row) = rows.next()? {
        let row_id = row.get::<_, u32>(0)?;
        span.add(row_id.into());
        let row_last = row.get::<_, u32>(1)?;
        let (parent, files_end) = (row.get(3)?, row.get(4)?);
        dir_ids(row_id, parent, files_end, row_last, saved.len())?;
        if let Some(ids) = ids.as_mut() {
            ids.hold(&Placed {
                id: row_id,
                parent,
                dir: Some((files_end, row_last)),
            })?;
        }
        let id = row_id.saturating_sub(base);
        let last = row_last.saturating_sub(base);
        while open.last().is_some_and(|&l| id > l) {
            open.pop();
        }
        if inside.is_some_and(|l| id > l) {
            inside = None;
        }
        let depth = above_root.len() + open.len();
        if components.len() <= depth {
            components.push(Vec::new());
        }
        let name = &mut components[depth];
        name.clear();
        // The scan root's row holds its whole path; the rules read the
        // view's root by its last component, as the walk names it.
        if id == 0 {
            name.extend_from_slice(&view.name(0));
        } else {
            let bytes = row.get_ref(2)?.as_bytes()?;
            name_fits("dirs", row_id, bytes)?;
            name.extend_from_slice(bytes);
        }
        open.push(last);
        if inside.is_none()
            && let Some(class) = classes.of_dir(&components[..=depth])
        {
            ranges.push((id, last, class));
            inside = Some(last);
        }
    }
    if let Some(ids) = ids {
        ids.done()?;
    }
    Ok((ranges, Some(span)))
}

/// A count or size read from a signed column, which holds an unsigned
/// value past 2^63 - 1 as the signed one with the same bits.
fn unsigned(n: i64) -> u64 {
    n.cast_unsigned()
}

/// A class's place in [`Class::ALL`].
fn index(class: Class) -> usize {
    Class::ALL.iter().position(|&c| c == class).unwrap_or(0)
}

mod largest;

#[cfg(test)]
mod tests;
