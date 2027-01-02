//! `stale`: large files nobody has changed since a cutoff, measured from
//! now (not from the scan): `mtime` and `ctime` both before it, and with
//! `--atime` the access time too, which only a scan with `--attrs full`
//! holds (the flag implies it for the scan the verb runs or chooses). On a
//! volume where only the first read after a change moves the access time
//! ([`duscope_walk::AtimeUpdates::FirstRead`]), a file read since its last
//! change shows that first read, however often it was read after: `--atime`
//! keeps a file there only when its access time is earlier than its
//! modification time. A read never moves an access time equal to the
//! modification time, so a file whose two times are equal is left out, read
//! or not: a miss on the safe side.

use crate::CoreError;
use crate::envelope::{StaleEntry, name_fields, path_fields};

use super::ties::Shared;
use super::{
    After, Cut, Filters, Page, SizeKind, SortKey, TreeView, attrs_not_collected, flag_names, ids,
    joined, kind_name, next_after, ranked_after, ranked_page, remain, timegrammar::iso8601,
};

/// `stale`'s default `--min-size`: 10 MiB.
pub const DEFAULT_MIN_SIZE: u64 = 10 << 20;

/// What `stale` was asked.
#[derive(Debug, Clone, Default)]
pub struct StaleQuery {
    /// Now, Unix nanoseconds.
    pub now: i64,
    /// `--older-than`, in nanoseconds: the cutoff is now minus this.
    pub older_than: i64,
    /// `--atime`: the access time must be older too.
    pub atime: bool,
    /// The devices of the volumes where only the first read after a change
    /// moves the access time: with `atime`, a file on one is kept only
    /// when no read followed its last change (its access time is earlier
    /// than its modification time; equal times are left out).
    pub first_read: Vec<u64>,
    /// `--min-size`.
    pub min_size: u64,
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

impl StaleQuery {
    /// Its cut, as an index reads it: the files unchanged since the cutoff
    /// and at least `--min-size`, with the filters that read no path;
    /// `None` when a filter reads paths.
    pub(crate) fn cut(&self) -> Option<Cut> {
        let mut cut = Cut::of(&self.filters, self.size)?;
        cut.min_size = cut.min_size.max(self.min_size);
        cut.unchanged_before = Some(self.now.saturating_sub(self.older_than));
        cut.atime = self.atime;
        if self.atime {
            cut.first_read.clone_from(&self.first_read);
        }
        Some(cut)
    }
}

/// `stale`'s rows, ranked and not yet built: their ids in order and what
/// the page says of them. Rows are built one at a time from it
/// ([`StaleRows::rows`]), for a writer that streams them, or all at once
/// ([`StaleRows::page`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StaleRows {
    /// The rows' ids, in order.
    pub ids: Vec<u32>,
    /// Rows matched before `--limit`, those of earlier pages included.
    pub total_count: u64,
    /// Where the next page starts, when rows remain.
    pub next: Option<After>,
    /// Whether rows remain after this page.
    pub truncated: bool,
    /// The rows' paths, each spelled from the last one's as it is built.
    paths: Shared,
}

impl StaleRows {
    /// The row of `id`, one of [`StaleRows::ids`].
    pub fn row(&self, view: &(impl TreeView + ?Sized), id: u32) -> StaleEntry {
        let node = view.node(id);
        let path_bytes = joined(view.root_path(), &self.paths.spell(view, id));
        let (path, path_raw) = path_fields(&path_bytes);
        let (name, name_raw) = name_fields(&view.name(id));
        StaleEntry {
            path,
            path_bytes,
            name,
            name_raw,
            kind: kind_name(node.kind),
            allocated_bytes: node.allocated,
            apparent_bytes: node.apparent,
            mtime: iso8601(node.mtime_ns),
            ctime: node.ctime().map(iso8601),
            atime: node.atime_ns.map(iso8601),
            nlink: node.links(),
            flags: flag_names(&node),
            path_raw,
        }
    }

    /// The rows in order, each built as it is read.
    pub fn rows<'a, V: TreeView + ?Sized>(
        &'a self,
        view: &'a V,
    ) -> impl Iterator<Item = StaleEntry> + 'a {
        self.ids.iter().map(move |&id| self.row(view, id))
    }

    /// The page: every row built.
    pub fn page(self, view: &(impl TreeView + ?Sized)) -> Page<StaleEntry> {
        Page {
            entries: self.rows(view).collect(),
            total_count: self.total_count,
            next: self.next,
            truncated: self.truncated,
        }
    }
}

/// The stale files under the root of `view`.
pub fn stale(
    view: &(impl TreeView + ?Sized),
    q: &StaleQuery,
) -> Result<Page<StaleEntry>, CoreError> {
    Ok(stale_rows(view, q)?.page(view))
}

/// The device the entry `id` lies on: that of the innermost of `roots`
/// (in id order, each holding the ids to its last) that holds it.
fn device_of(roots: &[super::VolumeRoot], id: u32) -> u64 {
    let before = roots.partition_point(|r| r.id <= id);
    roots[..before]
        .iter()
        .rev()
        .find(|r| r.last >= id)
        .map_or(0, |r| r.dev)
}

/// [`stale`]'s rows, ranked and not yet built.
pub fn stale_rows(view: &(impl TreeView + ?Sized), q: &StaleQuery) -> Result<StaleRows, CoreError> {
    if !view.full_attrs() {
        if q.atime {
            return Err(attrs_not_collected("stale --atime"));
        }
        if q.filters.needs_full() {
            return Err(attrs_not_collected("--time atime or btime"));
        }
    }
    if view.is_empty() {
        return Ok(StaleRows::default());
    }
    let cutoff = q.now.saturating_sub(q.older_than);
    let root = view.node(0);
    let after = q.after.as_ref();
    let seen = after.map_or(0, |a| a.seen);
    // From the view's own ranking where it has one (the index's plans):
    // the same cut, with the filters that read no path, in the same order.
    let ranked = (root.is_dir() && q.sort == SortKey::Size && !q.reverse)
        .then(|| q.cut())
        .flatten()
        .zip(q.limit)
        .and_then(|(cut, limit)| ranked_page(view, cut, limit, after));
    // The volumes each file may lie on, where a fact of its volume decides.
    let roots = if q.atime && !q.first_read.is_empty() {
        view.volume_roots(0)
    } else {
        Vec::new()
    };
    let candidates = ids(view, 0, root.last_id).filter(|&id| {
        let node = view.node(id);
        !node.is_dir()
            && node.mtime_ns < cutoff
            && node.ctime().is_none_or(|ctime| ctime < cutoff)
            && (!q.atime
                || node.atime_ns.is_some_and(|atime| {
                    atime < cutoff
                        && (atime < node.mtime_ns || !q.first_read.contains(&device_of(&roots, id)))
                }))
            && node.size(q.size) >= q.min_size
            && q.filters.keeps(view, &node, q.size)
    });
    let (ids, total_count) = match ranked {
        Some(r) => (r.ids, r.total_count),
        None => ranked_after(
            view,
            candidates,
            q.sort,
            q.reverse,
            q.limit,
            |node: &super::Node| node.size(q.size),
            after,
        ),
    };
    let next = next_after(view, &ids, q.sort, q.size, seen, total_count);
    Ok(StaleRows {
        truncated: remain(seen, ids.len(), total_count),
        ids,
        total_count,
        next,
        paths: Shared::default(),
    })
}
