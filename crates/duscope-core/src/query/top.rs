//! `top`: the largest directories (or files) under the root.
//!
//! The rows are the directories at depth `--depth` (default 1; depth counts
//! from 1), and the shallower directories that have no subdirectories, so
//! the rows split the tree without nesting. With cut-through, a row whose
//! directory holds a child directory of at least 80% of its bytes is
//! replaced by that child, up to three levels down, and `via` names the
//! directories cut through (which is how `Library/Containers` stands beside
//! `Movies`). The filters judge the rows as listed, after cut-through.
//! `--files` lists files instead, at any depth unless `--depth` is given.
//! Each row's share of the root is of the bytes it is charged with, as in
//! `tree`: a file whose bytes are charged elsewhere (a later hard link, a
//! clone) has a share of nothing, so the shares add up.

use std::collections::HashMap;

use crate::envelope::{TopEntry, name_fields, path_fields};

use super::ties::Shared;
use super::{
    After, Cut, Filters, Node, Page, SizeKind, SortKey, TreeView, abs_path, flag_names, ids,
    joined, kind_name, next_after, pct, ranked_after, ranked_page, remain, timegrammar::iso8601,
};

/// A child holding at least this share of its directory replaces it.
const CUT_THROUGH_PCT: u64 = 80;
/// How many levels a row may be cut through.
const CUT_THROUGH_LEVELS: usize = 3;

/// What `top` was asked.
#[derive(Debug, Clone, Default)]
pub struct TopQuery {
    /// `--depth`, from 1; `None` is 1 for directories and unlimited for
    /// files.
    pub depth: Option<u32>,
    /// Off with `--no-cut-through`.
    pub cut_through: bool,
    /// `--files`.
    pub files: bool,
    /// The shared filters.
    pub filters: Filters,
    /// `--sort`.
    pub sort: SortKey,
    /// `-r`.
    pub reverse: bool,
    /// `--limit`; `None` returns every row.
    pub limit: Option<usize>,
    /// The size rows are ranked and shown by.
    pub size: SizeKind,
    /// `--cursor`: the page after this row.
    pub after: Option<After>,
}

impl TopQuery {
    /// What `--files` keeps, as an index reads it: the filters that read
    /// no path, and the depth; `None` when a filter reads paths.
    pub(crate) fn cut(&self) -> Option<Cut> {
        let mut cut = Cut::of(&self.filters, self.size)?;
        cut.max_depth = match (cut.max_depth, self.depth) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Some(cut)
    }
}

/// `top`'s rows, ranked and not yet built: their ids in order, what the
/// page says of them, and what each row needs besides its entry. Rows are
/// built one at a time from it ([`TopRows::rows`]), for a writer that
/// streams them, or all at once ([`TopRows::page`]).
#[derive(Debug, Clone, PartialEq)]
pub struct TopRows {
    /// The rows' ids, in order.
    pub ids: Vec<u32>,
    /// Rows matched before `--limit`, those of earlier pages included.
    pub total_count: u64,
    /// Where the next page starts, when rows remain and the verb pages.
    pub next: Option<After>,
    /// Whether rows remain after this page.
    pub truncated: bool,
    /// The ids each row was cut through, for the rows that were.
    vias: HashMap<u32, Vec<u32>>,
    /// The root's size, which each row's share is of.
    root_total: u64,
    /// The size rows are shown by.
    size: SizeKind,
    /// The rows' paths, each spelled from the last one's as it is built.
    paths: Shared,
}

impl TopRows {
    /// No rows.
    fn none(size: SizeKind) -> TopRows {
        TopRows {
            ids: Vec::new(),
            total_count: 0,
            next: None,
            truncated: false,
            vias: HashMap::new(),
            root_total: 0,
            size,
            paths: Shared::default(),
        }
    }

    /// The row of `id`, one of [`TopRows::ids`].
    pub fn row(&self, view: &(impl TreeView + ?Sized), id: u32) -> TopEntry {
        let via = self.vias.get(&id).map(Vec::as_slice).unwrap_or_default();
        let path = joined(view.root_path(), &self.paths.spell(view, id));
        entry(view, &view.node(id), path, via, self.root_total, self.size)
    }

    /// The rows in order, each built as it is read.
    pub fn rows<'a, V: TreeView + ?Sized>(
        &'a self,
        view: &'a V,
    ) -> impl Iterator<Item = TopEntry> + 'a {
        self.ids.iter().map(move |&id| self.row(view, id))
    }

    /// The page: every row built.
    pub fn page(self, view: &(impl TreeView + ?Sized)) -> Page<TopEntry> {
        Page {
            entries: self.rows(view).collect(),
            total_count: self.total_count,
            next: self.next,
            truncated: self.truncated,
        }
    }
}

/// The largest entries under the root of `view`.
pub fn top(view: &(impl TreeView + ?Sized), q: &TopQuery) -> Page<TopEntry> {
    top_rows(view, q).page(view)
}

/// [`top`]'s rows, ranked and not yet built.
pub fn top_rows(view: &(impl TreeView + ?Sized), q: &TopQuery) -> TopRows {
    if view.is_empty() {
        return TopRows::none(q.size);
    }
    let root = view.node(0);
    let after = q.after.as_ref();
    let seen = after.map_or(0, |a| a.seen);
    // The ids each row was cut through, for the rows that were.
    let mut vias: HashMap<u32, Vec<u32>> = HashMap::new();
    let size_of = |node: &Node| node.size(q.size);
    // The largest files, from the view's own ranking where it has one (the
    // index's plans), kept to the filters that read no path and the depth.
    let from_view = (q.files && root.is_dir() && q.sort == SortKey::Size && !q.reverse)
        .then(|| q.cut())
        .flatten()
        .zip(q.limit)
        .and_then(|(cut, limit)| ranked_page(view, cut, limit, after));
    let (ids, total_count) = if let Some(from_view) = from_view {
        (from_view.ids, from_view.total_count)
    } else if q.files {
        // A root that is a file is its own one row. The files are ranked
        // as they are found, so only the rows --limit can keep are held.
        let max = q.depth.unwrap_or(u32::MAX);
        let candidates = ids(view, 0, root.last_id).filter(|&id| {
            let n = view.node(id);
            !n.is_dir() && n.depth <= max && q.filters.keeps(view, &n, q.size)
        });
        ranked_after(view, candidates, q.sort, q.reverse, q.limit, size_of, after)
    } else if root.is_dir() {
        let mut rows: Vec<u32> = Vec::new();
        let depth = q.depth.unwrap_or(1).max(1);
        let subdirs = |id: u32| view.child_dirs(id).into_iter().map(|(dir, _)| dir);
        let mut stack: Vec<u32> = subdirs(0).collect();
        while let Some(id) = stack.pop() {
            let node = view.node(id);
            let has_subdirs = node.last_id > node.files_end;
            if node.depth >= depth || !has_subdirs {
                // The filters judge the row that is listed: the directory,
                // or the one it is cut through to, whose path, depth and
                // size the row shows. Cut-through never enters a directory
                // --exclude leaves out.
                let (row, via) = if q.cut_through {
                    cut_through(view, node, q.size, &q.filters)
                } else {
                    (id, Vec::new())
                };
                if !q.filters.keeps(view, &view.node(row), q.size) {
                    continue;
                }
                if !via.is_empty() {
                    vias.insert(row, via);
                }
                rows.push(row);
            } else {
                stack.extend(subdirs(id));
            }
        }
        ranked_after(view, rows, q.sort, q.reverse, q.limit, size_of, after)
    } else {
        (Vec::new(), 0)
    };
    let next = next_after(view, &ids, q.sort, q.size, seen, total_count);
    TopRows {
        truncated: remain(seen, ids.len(), total_count),
        ids,
        total_count,
        next,
        vias,
        root_total: root.size(q.size),
        size: q.size,
        paths: Shared::default(),
    }
}

/// The row a directory becomes: itself, or the child it is cut through to,
/// never one `--exclude` leaves out.
fn cut_through<V: TreeView + ?Sized>(
    view: &V,
    mut node: Node,
    size: SizeKind,
    filters: &Filters,
) -> (u32, Vec<u32>) {
    let mut via = Vec::new();
    for _ in 0..CUT_THROUGH_LEVELS {
        let bytes = u128::from(node.size(size));
        let dominant = view
            .child_dirs(node.id)
            .into_iter()
            .map(|(id, _)| view.node(id))
            .find(|child| {
                u128::from(child.size(size)) * 100 >= bytes * u128::from(CUT_THROUGH_PCT)
            });
        match dominant {
            Some(child) if bytes > 0 && !filters.excludes(view, &child) => {
                via.push(node.id);
                node = child;
            }
            _ => break,
        }
    }
    (node.id, via)
}

/// The row of `node`.
fn entry(
    view: &(impl TreeView + ?Sized),
    node: &Node,
    path_bytes: Vec<u8>,
    via: &[u32],
    root_total: u64,
    size: SizeKind,
) -> TopEntry {
    let (path, path_raw) = path_fields(&path_bytes);
    let (name, name_raw) = name_fields(&view.name(node.id));
    TopEntry {
        path,
        path_bytes,
        name,
        name_raw,
        kind: kind_name(node.kind),
        depth: node.depth,
        allocated_bytes: node.allocated,
        apparent_bytes: node.apparent,
        pct_of_root: pct(node.counted(size), root_total),
        file_count: node.file_count,
        dir_count: node.dir_count,
        max_mtime: iso8601(node.max_mtime_ns),
        via: via
            .iter()
            .map(|&id| String::from_utf8_lossy(&abs_path(view, id)).into_owned())
            .collect(),
        flags: flag_names(node),
        path_raw,
    }
}
