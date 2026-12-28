//! `caches`: the regenerable cache directories under the root, by the cache
//! rules (`caches.toml`): a name with a marker file in an ancestor (a
//! `node_modules` with a `package.json` above it), a name under an ancestor
//! path (Xcode's `DerivedData`), or any directory holding a valid
//! `CACHEDIR.TAG`. A name without what confirms it is left out (precision
//! over recall) unless `loose`. A cache inside a cache is part of the outer
//! one, never a row of its own.
//!
//! One pass over the view in pre-order. A directory is judged once its own
//! files are read, before its subdirectories: by then the markers of every
//! directory above it are known, and whether it holds a `CACHEDIR.TAG`.
//! Markers above the root are asked of the caller; a tag's signature is
//! read from the filesystem.
//!
//! The pass reads every directory, and of the files only those it looks
//! at: a `CACHEDIR.TAG` and the rules' markers, the names taken from the
//! same rules that judge. Of a saved scan it reads the two from their own
//! tables, each in id order, and merges them (`Index::dirs_in`,
//! `Index::files_named`), so that no other file's row is read whole; past
//! a confirmed cache, both reads start again after its subtree.
//!
//! Under `loose`, a name without its marker is a row, but the pass goes on
//! inside it: a confirmed cache inside it shows the name was not a cache
//! (a `build` directory of tools, one of them with its `node_modules`), and
//! the row gives way to what is inside. Otherwise what is inside is part of
//! it.

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::{Ordering, Reverse};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use duscope_walk::glob::Set;
use globset::Glob;

use super::ties::{Decided, Ids, Place, Places, Spell, Speller};
use super::{
    After, Best, Filters, Node, Page, SizeKind, SortKey, TreeView, failed, next_after, pct,
    ranked_after, remain, timegrammar::iso8601,
};
use crate::envelope::{CacheEntry, ProjectEntry, name_fields, path_fields};
use crate::index::reader::{DirRow, FileRow, Nesting, Paged, Placed};
use crate::rules::{Caches, Confirm};

/// `caches`' default `--min-size`: 10 MiB.
pub const DEFAULT_MIN_SIZE: u64 = 10 << 20;

/// The file a valid tag is held in.
const TAG: &[u8] = b"CACHEDIR.TAG";

/// The label of the rule a valid `CACHEDIR.TAG` confirms.
const TAG_RULE: &str = "CACHEDIR.TAG";

/// The caches a `--by-project` row names, largest first; `cache_count`
/// counts them all.
pub const PROJECT_CACHES: usize = 10;

/// What `caches` was asked.
pub struct CachesQuery<'a> {
    /// The cache rules, the user's merged over the vendored ones.
    pub caches: &'a Caches,
    /// Whether the directory above the root at `dir` holds a file `name`:
    /// a saved scan's answer where it holds `dir`, else the filesystem's.
    pub above: &'a dyn Fn(&Path, &str) -> bool,
    /// `--loose`: a name without what confirms it is listed too.
    pub loose: bool,
    /// `--min-size`: smaller caches (or, by project, projects) are left out.
    pub min_size: u64,
    /// The shared filters, applied to the caches.
    pub filters: Filters,
    /// `--sort`.
    pub sort: SortKey,
    /// `-r`.
    pub reverse: bool,
    /// `--limit`; `None` returns every row.
    pub limit: Option<usize>,
    /// The size rows are ranked and shown by.
    pub size: SizeKind,
    /// `--cursor`: the page after this cache (each cache, not by project).
    pub after: Option<After>,
}

impl std::fmt::Debug for CachesQuery<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachesQuery")
            .field("loose", &self.loose)
            .field("min_size", &self.min_size)
            .finish_non_exhaustive()
    }
}

/// A cache found: the rule that names it, and its project. Its path, and
/// its project's, are spelled for its row alone ([`spelled`]).
#[derive(Debug, Clone)]
struct Found {
    id: u32,
    rule: String,
    regenerable_by: &'static str,
    project: Option<Project>,
    confirmed: bool,
    cachedir_tag: bool,
    /// The nearest unconfirmed row above it, under `loose`.
    loose_parent: Option<usize>,
    /// An unconfirmed row with a confirmed cache inside it.
    dropped: bool,
}

/// The directory holding a cache's marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Project {
    /// The root's ancestor with this many components ([`Above`]).
    Above(usize),
    /// The directory of the view with this id.
    Inside(u32),
}

/// The directory of the view that a project's caches all lie below: the
/// project's, or the root for none, or one above the root.
fn holding(project: Option<Project>) -> u32 {
    match project {
        Some(Project::Inside(id)) => id,
        _ => 0,
    }
}

impl Project {
    /// Its absolute path, as the pass spells it.
    fn path(self, view: &(impl TreeView + ?Sized)) -> Vec<u8> {
        match self {
            Project::Above(k) => {
                let mut dirs: Vec<&Path> = view.root_path().ancestors().skip(1).collect();
                dirs.reverse();
                dirs.get(k)
                    .map_or_else(Vec::new, |d| d.as_os_str().as_bytes().to_vec())
            }
            Project::Inside(id) => spelled(view, id),
        }
    }
}

/// The absolute path of directory `id` of `view` as the pass spells it
/// ([`Open::enter`]): the root's path, then each name below it, after a
/// `/` unless the path so far ends in one.
pub(super) fn spelled(view: &(impl TreeView + ?Sized), id: u32) -> Vec<u8> {
    // On a saved scan each step is held to the layout, as a path's is
    // ([`super::climbed`]).
    let saved = view.as_index().is_some();
    let mut names = Vec::new();
    let mut at = id;
    let mut node = None;
    while at != 0 {
        names.push(view.name(at));
        let child = node.take().unwrap_or_else(|| view.node(at));
        // A parent at or after its child is a damaged row, which the
        // view has reported; the climb ends there.
        if child.parent >= at {
            break;
        }
        if saved {
            node = Some(super::climbed(view, at, &child));
        }
        at = child.parent;
    }
    let root = view.root_path().as_os_str().as_bytes();
    // Built at its exact length, which the names give.
    let (mut len, mut last) = (root.len(), root.last().copied());
    for name in names.iter().rev() {
        if last != Some(b'/') {
            len += 1;
            last = Some(b'/');
        }
        len += name.len();
        last = name.last().copied().or(last);
    }
    let mut path = Vec::with_capacity(len);
    path.extend_from_slice(root);
    for name in names.iter().rev() {
        if path.last() != Some(&b'/') {
            path.push(b'/');
        }
        path.extend_from_slice(name);
    }
    path
}

/// `caches`' rows, ranked and not yet built: the caches listed, in order,
/// each with what the pass found of it, and what the page says of them.
/// Rows are built one at a time from it ([`CacheRows::rows`]), for a
/// writer that streams them, or all at once ([`CacheRows::page`]).
#[derive(Debug, Clone)]
pub struct CacheRows {
    /// Rows matched before `--limit`, those of earlier pages included.
    pub total_count: u64,
    /// Where the next page starts, when rows remain.
    pub next: Option<After>,
    /// Whether rows remain after this page.
    pub truncated: bool,
    /// The caches listed, in order.
    caches: Vec<Found>,
    /// The root's size, which each row's share is of.
    root_total: u64,
    /// The size rows are shown by.
    size: SizeKind,
    /// The rows' paths, in order ([`listed_paths`]), each taken out by the
    /// row built from it, so that the rows written do not hold a second
    /// copy of the paths: a row built again spells its path anew.
    paths: RefCell<Vec<(Vec<u8>, Within)>>,
}

/// Where the path of a listed cache's project is.
#[derive(Debug, Clone)]
enum Within {
    /// It has no project, or one above the root, whose path is the
    /// root's ancestor's.
    Not,
    /// The first bytes of the cache's path.
    Prefix(usize),
    /// Spelled apart: a project the cache's climb did not pass, which only
    /// a damaged scan's rows give.
    Apart(Vec<u8>),
}

/// The paths of the caches `found` lists, in its order, each with where
/// its project's is: spelled in the order of the caches in the scan, by
/// id, each from what it shares with the one spelled before it, so that a
/// directory on the paths is read once, whatever order the ranking put
/// them in.
fn listed_paths(view: &(impl TreeView + ?Sized), found: &[Found]) -> Vec<(Vec<u8>, Within)> {
    let mut by_id: Vec<(u32, usize)> = (0..).zip(found).map(|(at, f)| (f.id, at)).collect();
    by_id.sort_unstable();
    let mut paths: Vec<(Vec<u8>, Within)> = vec![(Vec::new(), Within::Not); found.len()];
    let mut speller = Speller::new(Spell::Abs);
    for (id, at) in by_id {
        let path = speller.spell(view, id);
        // A project inside the view holds the cache: its path is one the
        // cache's climbed.
        let within = match found.get(at).and_then(|f| f.project) {
            Some(Project::Inside(project)) => speller
                .above_len(project)
                .map_or_else(|| Within::Apart(spelled(view, project)), Within::Prefix),
            _ => Within::Not,
        };
        if let Some(slot) = paths.get_mut(at) {
            *slot = (path, within);
        }
    }
    paths
}

impl CacheRows {
    /// How many rows there are.
    pub fn len(&self) -> usize {
        self.caches.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.caches.is_empty()
    }

    /// The row at `at`, counted from 0.
    pub fn row(&self, view: &(impl TreeView + ?Sized), at: usize) -> CacheEntry {
        let f = &self.caches[at];
        let node = view.node(f.id);
        let (name, name_raw) = name_fields(&view.name(f.id));
        // A path spelled whole is never empty: an empty one was taken out
        // by this row, built before.
        let listed = self
            .paths
            .borrow_mut()
            .get_mut(at)
            .filter(|(path, _)| !path.is_empty())
            .map(|(path, within)| (std::mem::take(path), std::mem::replace(within, Within::Not)));
        let (path_bytes, project) = match listed {
            Some((path, within)) => {
                let project = match within {
                    Within::Prefix(len) => path.get(..len).map(<[u8]>::to_vec),
                    Within::Apart(project) => Some(project),
                    Within::Not => f.project.map(|p| p.path(view)),
                };
                (path, project)
            }
            None => (spelled(view, f.id), f.project.map(|p| p.path(view))),
        };
        let (path, path_raw) = path_fields(&path_bytes);
        let (project_root, project_root_raw) = project
            .as_deref()
            .map(path_fields)
            .map_or((None, None), |(p, raw)| (Some(p), raw));
        CacheEntry {
            path,
            path_bytes,
            name,
            name_raw,
            rule: f.rule.clone(),
            regenerable_by: f.regenerable_by,
            project_root,
            project_bytes: project.unwrap_or_default(),
            confirmed: f.confirmed,
            cachedir_tag: f.cachedir_tag,
            allocated_bytes: node.allocated,
            apparent_bytes: node.apparent,
            pct_of_root: pct(node.size(self.size), self.root_total),
            file_count: node.file_count,
            max_mtime: iso8601(node.max_mtime_ns),
            path_raw,
            project_root_raw,
        }
    }

    /// The rows in order, each built as it is read.
    pub fn rows<'a, V: TreeView + ?Sized>(
        &'a self,
        view: &'a V,
    ) -> impl Iterator<Item = CacheEntry> + 'a {
        (0..self.caches.len()).map(move |at| self.row(view, at))
    }

    /// The page: every row built.
    pub fn page(self, view: &(impl TreeView + ?Sized)) -> Page<CacheEntry> {
        Page {
            entries: self.rows(view).collect(),
            total_count: self.total_count,
            next: self.next,
            truncated: self.truncated,
        }
    }
}

/// The cache directories under the root of `view`, largest first.
pub fn caches(view: &(impl TreeView + ?Sized), q: &CachesQuery<'_>) -> Page<CacheEntry> {
    cache_rows(view, q).page(view)
}

/// [`caches`]' rows, ranked and not yet built.
pub fn cache_rows(view: &(impl TreeView + ?Sized), q: &CachesQuery<'_>) -> CacheRows {
    let found = find(view, q);
    let candidates = found.iter().map(|f| f.id).filter(|&id| {
        let node = view.node(id);
        node.size(q.size) >= q.min_size && q.filters.keeps(view, &node, q.size)
    });
    let after = q.after.as_ref();
    let seen = after.map_or(0, |a| a.seen);
    let size_of = |node: &super::Node| node.size(q.size);
    let (ids, total_count) =
        ranked_after(view, candidates, q.sort, q.reverse, q.limit, size_of, after);
    let next = next_after(view, &ids, q.sort, q.size, seen, total_count);
    let root_total = if view.is_empty() {
        0
    } else {
        view.node(0).size(q.size)
    };
    // Each directory is found once.
    let mut by_id: BTreeMap<u32, Found> = found.into_iter().map(|f| (f.id, f)).collect();
    let caches: Vec<Found> = ids.iter().filter_map(|id| by_id.remove(id)).collect();
    drop(by_id);
    let paths = listed_paths(view, &caches);
    CacheRows {
        truncated: remain(seen, caches.len(), total_count),
        total_count,
        next,
        caches,
        root_total,
        size: q.size,
        paths: RefCell::new(paths),
    }
}

/// One project's caches, as they are summed.
#[derive(Debug, Clone)]
struct Group {
    allocated: u64,
    apparent: u64,
    newest_ns: i64,
    /// Each cache's size and id.
    caches: Vec<(u64, u32)>,
}

/// A project as its row lists it.
#[derive(Debug, Clone)]
struct Listed {
    allocated: u64,
    apparent: u64,
    newest_ns: i64,
    /// How many caches it holds.
    count: u64,
    /// The paths of the largest, largest first ([`PROJECT_CACHES`]):
    /// each the bytes of the project's path it starts with, and the rest
    /// of it, so that a row holds its project's path once.
    largest: Vec<(usize, Vec<u8>)>,
}

/// `caches --by-project`'s rows, ranked and not yet built: each project
/// listed, in order, with its caches, and what the page says of them. A
/// row reads nothing more of the scan; rows are built one at a time from
/// it ([`ProjectRows::rows`]), for a writer that streams them, or all at
/// once ([`ProjectRows::page`]).
#[derive(Debug, Clone)]
pub struct ProjectRows {
    /// Projects matched before `--limit`.
    pub total_count: u64,
    /// Whether projects remain after these.
    pub truncated: bool,
    /// The projects listed, in order: each one's path (`None` for the
    /// caches no marker confirms) and caches.
    projects: Vec<(Option<Vec<u8>>, Listed)>,
}

impl ProjectRows {
    /// How many rows there are.
    pub fn len(&self) -> usize {
        self.projects.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.projects.is_empty()
    }

    /// The row at `at`, counted from 0.
    pub fn row(&self, at: usize) -> ProjectEntry {
        let (project, group) = &self.projects[at];
        let above = project.as_deref().unwrap_or_default();
        let (project_root, project_root_raw) = project
            .as_deref()
            .map(path_fields)
            .map_or((None, None), |(p, raw)| (Some(p), raw));
        ProjectEntry {
            project_root,
            path_bytes: project.clone().unwrap_or_default(),
            allocated_bytes: group.allocated,
            apparent_bytes: group.apparent,
            cache_count: group.count,
            max_mtime: iso8601(group.newest_ns),
            caches: group
                .largest
                .iter()
                .map(|(shared, rest)| {
                    let mut path = Vec::with_capacity(shared + rest.len());
                    path.extend_from_slice(above.get(..*shared).unwrap_or_default());
                    path.extend_from_slice(rest);
                    String::from_utf8_lossy(&path).into_owned()
                })
                .collect(),
            project_root_raw,
        }
    }

    /// The rows in order, each built as it is read.
    pub fn rows(&self) -> impl Iterator<Item = ProjectEntry> + '_ {
        (0..self.projects.len()).map(move |at| self.row(at))
    }

    /// The page: every row built.
    pub fn page(self) -> Page<ProjectEntry> {
        Page {
            entries: self.rows().collect(),
            total_count: self.total_count,
            next: None,
            truncated: self.truncated,
        }
    }
}

/// The caches under the root of `view`, grouped by the directory holding
/// their marker, largest first; the caches no marker confirms form one
/// group of their own, whose `project_root` is null.
pub fn projects(view: &(impl TreeView + ?Sized), q: &CachesQuery<'_>) -> Page<ProjectEntry> {
    project_rows(view, q).page()
}

/// [`projects`]' rows, ranked and not yet built.
pub fn project_rows(view: &(impl TreeView + ?Sized), q: &CachesQuery<'_>) -> ProjectRows {
    let found = find(view, q);
    let mut groups: BTreeMap<Option<Project>, Group> = BTreeMap::new();
    for f in found {
        let node = view.node(f.id);
        if !q.filters.keeps(view, &node, q.size) {
            continue;
        }
        let group = groups.entry(f.project).or_insert(Group {
            allocated: 0,
            apparent: 0,
            newest_ns: i64::MIN,
            caches: Vec::new(),
        });
        group.allocated += node.allocated;
        group.apparent += node.apparent;
        group.newest_ns = group.newest_ns.max(node.max_mtime_ns);
        group.caches.push((node.size(q.size), f.id));
    }
    let size = |g: &Group| match q.size {
        SizeKind::Allocated => g.allocated,
        SizeKind::Apparent => g.apparent,
    };
    // By the key, then the project's path, spelled only for a project
    // listed, or kept beside another of its key; then as the groups' map
    // orders projects of one path: the caches no marker confirms, and the
    // directories above the root, before the directories of the view by id.
    let paths_reversed = q.reverse && q.sort == SortKey::Path;
    let mut best = Best::new(q.limit.unwrap_or(usize::MAX), paths_reversed);
    for (project, mut group) in groups {
        // A project's newest time is recursive over the part of it the view
        // holds: its directory, or the root for one above the root. The
        // caches no marker confirms are no project: theirs alone.
        if project.is_some() {
            group.newest_ns = i64::max(group.newest_ns, view.node(holding(project)).max_mtime_ns);
        }
        if size(&group) < q.min_size {
            continue;
        }
        let value = match q.sort {
            SortKey::Size => -i128::from(size(&group)),
            SortKey::Count => -(group.caches.len() as i128),
            SortKey::Mtime => -i128::from(group.newest_ns),
            SortKey::Path => 0,
        };
        let value = if q.reverse { -value } else { value };
        let seq = match project {
            Some(Project::Inside(id)) => u64::from(id) + 1,
            _ => 0,
        };
        best.offer(value, seq, (project, group));
    }
    let total_count = best.offered();
    let speller = RefCell::new(Speller::new(Spell::Abs));
    let places = Projects {
        view,
        speller: &speller,
    };
    // The projects listed, in order, each with its largest caches, path
    // among equals; then the paths of both, spelled in the scan's order.
    let mut listing = best.listing(&places).map(|(project, group)| {
        let mut largest = Best::new(PROJECT_CACHES, false);
        for (seq, &(bytes, id)) in (0u64..).zip(&group.caches) {
            largest.offer(Reverse(bytes), seq, id);
        }
        // Caches of one size are placed from their project down, so that
        // the directories above it are read for none of them.
        let ids = Ids {
            view,
            speller: &speller,
            top: holding(project),
        };
        let caches = largest.listing(&ids).map(|id| (id, None));
        (project, group, caches)
    });
    spell_projects(view, &mut listing);
    listing.sort_runs();
    let mut projects: Vec<(Option<Vec<u8>>, Listed)> = Vec::with_capacity(listing.rows.len());
    for (path, _, (project, group, mut caches)) in listing.rows {
        let path = path.unwrap_or_else(|| project.map(|p| p.path(view)));
        let above = path.as_deref().unwrap_or_default();
        caches.sort_runs_by(|a, b| {
            let paths = match (&a.2.1, &b.2.1) {
                (Some(x), Some(y)) => joined_cmp(above, x, y),
                (x, y) => x.is_some().cmp(&y.is_some()),
            };
            paths.then(a.1.cmp(&b.1))
        });
        let largest = caches
            .rows
            .into_iter()
            .map(|(whole, _, (id, held))| match held {
                Some(held) => held,
                None => below(path.as_deref(), whole.unwrap_or_else(|| spelled(view, id))),
            })
            .collect();
        projects.push((
            path,
            Listed {
                allocated: group.allocated,
                apparent: group.apparent,
                newest_ns: group.newest_ns,
                count: group.caches.len() as u64,
                largest,
            },
        ));
    }
    ProjectRows {
        truncated: remain(0, projects.len(), total_count),
        total_count,
        projects,
    }
}

/// The projects listed, each with its caches listed: an entry of the
/// listing, its path where one was spelled to place it.
type ProjectListing = super::Listing<Option<Vec<u8>>, (Option<Project>, Group, CacheListing)>;

/// A project's caches listed: each one's id and, once spelled, its path as
/// the project's first bytes it holds and the rest ([`below`]); a whole
/// path where one was spelled to place it.
type CacheListing = super::Listing<Vec<u8>, (u32, Option<(usize, Vec<u8>)>)>;

/// Spells the paths of the projects `listing` lists and of their caches
/// listed that have none: all of them in the order of their directories
/// in the scan, by id, each from what it shares with the one spelled
/// before it, so that a directory on the paths listed is read once,
/// whatever order the keys put the projects in. A project's directory
/// comes before its caches', which lie below it, so each cache's path is
/// held as the part after its project's.
fn spell_projects(view: &(impl TreeView + ?Sized), listing: &mut ProjectListing) {
    // Each path to spell: its directory, its project's place in the
    // listing, and which of the project's caches it is, if one.
    let mut todo: Vec<(u32, usize, Option<usize>)> = Vec::new();
    for (at, (path, _, (project, _, caches))) in listing.rows.iter_mut().enumerate() {
        if path.is_none() {
            match project {
                Some(Project::Inside(id)) => todo.push((*id, at, None)),
                _ => *path = Some(project.map(|p| p.path(view))),
            }
        }
        for (i, (whole, _, (id, _))) in caches.rows.iter().enumerate() {
            if whole.is_none() {
                todo.push((*id, at, Some(i)));
            }
        }
    }
    todo.sort_unstable();
    let mut speller = Speller::new(Spell::Abs);
    for (id, at, cache) in todo {
        let bytes = speller.spell(view, id);
        let Some((path, _, (_, _, caches))) = listing.rows.get_mut(at) else {
            continue;
        };
        match cache {
            None => *path = Some(Some(bytes)),
            Some(i) => {
                let project = path.as_ref().and_then(Option::as_deref);
                if let Some((_, _, (_, held))) = caches.rows.get_mut(i) {
                    *held = Some(below(project, bytes));
                }
            }
        }
    }
}

/// Orders two caches' paths, each held as the first `shared` bytes of its
/// project's path `above` and the `rest`, as the paths themselves are
/// ordered, comparing none of the bytes of `above` both hold: all of them
/// for two caches of one project, whose rests are compared alone.
fn joined_cmp(above: &[u8], a: &(usize, Vec<u8>), b: &(usize, Vec<u8>)) -> Ordering {
    let head = |(shared, _): &(usize, Vec<u8>)| above.get(..*shared).unwrap_or_default();
    let (a_head, b_head) = (head(a), head(b));
    if a_head.len() == b_head.len() {
        return a.1.cmp(&b.1);
    }
    let both = a_head.len().min(b_head.len());
    let a_rest = a_head.get(both..).unwrap_or_default().iter().chain(&a.1);
    let b_rest = b_head.get(both..).unwrap_or_default().iter().chain(&b.1);
    a_rest.cmp(b_rest)
}

/// A cache's `path` as a row holds it below its project's path `project`:
/// the bytes of the project's path it starts with, and the rest of it.
fn below(project: Option<&[u8]>, path: Vec<u8>) -> (usize, Vec<u8>) {
    let shared = project
        .filter(|project| path.starts_with(project))
        .map_or(0, <[u8]>::len);
    if shared == 0 {
        return (0, path);
    }
    (shared, path.get(shared..).unwrap_or_default().to_vec())
}

/// The projects `caches --by-project` ranks, as rows of one key are placed
/// by their paths: the caches no marker confirms first, which have none;
/// then the root's ancestors, whose paths are a prefix of the root's and
/// are spelled from it; then the directories of the view, by their places.
struct Projects<'a, V: TreeView + ?Sized> {
    view: &'a V,
    speller: &'a RefCell<Speller>,
}

impl<V: TreeView + ?Sized> Projects<'_, V> {
    /// How the path of the root's ancestor `k` compares with a
    /// directory's of the view, which starts with the root's.
    fn above_root(&self, k: usize) -> Decided {
        let above = Project::Above(k).path(self.view);
        let root = self.view.root_path().as_os_str().as_bytes();
        let n = above.len().min(root.len());
        match above.get(..n).cmp(&root.get(..n)) {
            Ordering::Equal if above.len() < root.len() => Decided::Order(Ordering::Less),
            Ordering::Equal => Decided::Spell,
            order => Decided::Order(order),
        }
    }
}

impl<V: TreeView + ?Sized> Places for Projects<'_, V> {
    type Row = (Option<Project>, Group);
    type Path = Option<Vec<u8>>;

    fn place(&self, (project, _): &Self::Row) -> Place {
        match project {
            Some(Project::Inside(id)) => Place::Node { tree: 0, id: *id },
            _ => Place::Apart,
        }
    }

    fn decide(&self, (a, _): &Self::Row, (b, _): &Self::Row) -> Decided {
        match (a, b) {
            (None, None) => Decided::Order(Ordering::Equal),
            (None, Some(_)) => Decided::Order(Ordering::Less),
            (Some(_), None) => Decided::Order(Ordering::Greater),
            (Some(Project::Inside(_)), Some(Project::Inside(_))) => Decided::Tree,
            // Spelled from the root's path, with no read of the view.
            (Some(Project::Above(_)), Some(Project::Above(_))) => Decided::Spell,
            (Some(Project::Above(k)), Some(Project::Inside(_))) => self.above_root(*k),
            (Some(Project::Inside(_)), Some(Project::Above(k))) => match self.above_root(*k) {
                Decided::Order(order) => Decided::Order(order.reverse()),
                decided => decided,
            },
        }
    }

    fn node(&self, _: u8, id: u32) -> Node {
        self.view.node(id)
    }

    fn name(&self, _: u8, id: u32) -> Cow<'_, [u8]> {
        self.view.name(id)
    }

    fn leaf_name(&self, _: &Self::Row) -> Cow<'_, [u8]> {
        Cow::Borrowed(&[])
    }

    fn spell(&self, (project, _): &Self::Row) -> Option<Vec<u8>> {
        project.map(|p| match p {
            Project::Inside(id) => self.speller.borrow_mut().spell(self.view, id),
            Project::Above(_) => p.path(self.view),
        })
    }
}

/// A directory open above the entry being read.
struct Open {
    id: u32,
    files_end: u32,
    last: u32,
    /// Its path's length in the pass's path buffer.
    len: usize,
    /// Where its name starts in that path.
    name_at: usize,
    /// The markers among its own files, by their index in the pass's list.
    markers: Vec<usize>,
    /// Whether its own files include a `CACHEDIR.TAG`.
    tag: bool,
    judged: bool,
    /// The unconfirmed row it is, or the nearest one above it.
    loose: Option<usize>,
}

impl Open {
    /// The directory `entry`, whose own files and subtree end at `ids`,
    /// entered from `parent`, the innermost directory open, its path put in
    /// the pass's path buffer `path`.
    fn enter(entry: &Item<'_>, ids: (u32, u32), parent: Option<&Open>, path: &mut Vec<u8>) -> Open {
        let mut name_at = path.len();
        if let Some(parent) = parent {
            path.truncate(parent.len);
            if path.last() != Some(&b'/') {
                path.push(b'/');
            }
            name_at = path.len();
            path.extend_from_slice(&entry.name);
        }
        Open {
            id: entry.id,
            files_end: ids.0,
            last: ids.1,
            len: path.len(),
            name_at,
            markers: Vec::new(),
            tag: false,
            judged: false,
            loose: parent.and_then(|o| o.loose),
        }
    }

    /// Notes that the directory holds a file `name`: the tag, or one of
    /// `markers`.
    fn holds(&mut self, name: &[u8], markers: &[&str]) {
        if name == TAG {
            self.tag = true;
        }
        if let Some(i) = markers.iter().position(|m| m.as_bytes() == name)
            && !self.markers.contains(&i)
        {
            self.markers.push(i);
        }
    }
}

/// What every directory of the pass is judged with.
struct Judge<'a> {
    q: &'a CachesQuery<'a>,
    /// The rules' names: a directory none matches is judged only for a
    /// `CACHEDIR.TAG`.
    names: Option<Set>,
    /// The marker names of the rules.
    markers: Vec<&'a str>,
    above: Above<'a>,
}

/// The marker names of the rules, each once, in the rules' order.
fn rule_markers(caches: &Caches) -> Vec<&str> {
    let mut markers: Vec<&str> = Vec::new();
    for rule in caches.rules() {
        if let Confirm::Markers(ms) = &rule.confirm {
            for m in ms {
                if !markers.contains(&m.as_str()) {
                    markers.push(m);
                }
            }
        }
    }
    markers
}

/// The names of the only files the pass reads: the tag, and `markers`.
fn looked_for<'a>(markers: &[&'a str]) -> Vec<&'a [u8]> {
    let mut names: Vec<&[u8]> = vec![TAG];
    names.extend(markers.iter().map(|m| m.as_bytes()).filter(|&m| m != TAG));
    names
}

/// Every cache under the root, outermost only, in pre-order.
fn find(view: &(impl TreeView + ?Sized), q: &CachesQuery<'_>) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    if view.is_empty() || !view.node(0).is_dir() {
        return found;
    }
    let markers = rule_markers(q.caches);
    let wanted = looked_for(&markers);
    let names: Vec<Glob> = q
        .caches
        .rules()
        .iter()
        .filter_map(|rule| rule.name.as_deref().and_then(|n| Glob::new(n).ok()))
        .collect();
    let mut judge = Judge {
        q,
        // Without the set, every directory is judged.
        names: Set::new(&names, q.caches.limits()).ok(),
        markers,
        above: Above::new(view.root_path(), q.above),
    };
    let last = view.node(0).last_id;
    let mut path: Vec<u8> = view.root_path().as_os_str().as_bytes().to_vec();
    let mut open: Vec<Open> = Vec::new();
    let mut entries = Entries::new(view, last, &wanted);
    let mut next = entries.next();
    // Each entry read held to where those before it place it, in the
    // scan's ids: a directory whose `last_id` takes in a later sibling
    // fails at the sibling, which would be read as under it.
    let base = view.as_index().map_or(0, |(_, base)| base);
    let mut nesting = Nesting::new(base);
    // The first id not passed: the entries before it are read, or inside a
    // cache passed over.
    let mut passed = 0;
    loop {
        // The id of the entry read next; past the last once none is left.
        let mut id = next
            .as_ref()
            .map_or(last.saturating_add(1), |e| e.id)
            .max(passed);
        // Settle the directories `id` is past: judge each once its own
        // files are read, close each once its subtree is. An unjudged
        // directory is the innermost one open, and the path buffer holds
        // its path.
        while let Some((top, outer)) = open.split_last_mut() {
            if !top.judged && id > top.files_end {
                top.judged = true;
                path.truncate(top.len);
                let Some(cache) = judge.judge(view, top, outer, &path) else {
                    continue;
                };
                if cache.confirmed {
                    // A confirmed cache: the unconfirmed rows above it were
                    // not caches, and what is inside it is part of it.
                    let mut at = top.loose;
                    while let Some(i) = at {
                        found[i].dropped = true;
                        at = found[i].loose_parent;
                    }
                    found.push(cache);
                    id = id.max(top.last.saturating_add(1));
                    open.pop();
                } else {
                    top.loose = Some(found.len());
                    found.push(cache);
                }
            } else if id > top.last {
                open.pop();
            } else {
                break;
            }
        }
        passed = id;
        if id > last || failed(view) {
            break;
        }
        let Some(entry) = next.take() else {
            break;
        };
        if let Err(e) = nesting.hold(&entry.placed(base)) {
            if let Some((index, _)) = view.as_index() {
                index.fail(&e);
            }
            break;
        }
        if entry.id < id {
            // Inside a cache confirmed: read on from past it.
            entries.skip_to(id);
            next = entries.next();
            continue;
        }
        match entry.dir {
            Some(ids) => {
                let dir = Open::enter(&entry, ids, open.last(), &mut path);
                open.push(dir);
            }
            None => {
                if let Some(parent) = open.last_mut() {
                    parent.holds(&entry.name, &judge.markers);
                }
            }
        }
        next = entries.next();
    }
    standing(found)
}

/// An entry the pass reads: a directory, with the last ids of its own files
/// and of its subtree, or a file it looks for; and its parent's id.
struct Item<'v> {
    id: u32,
    parent: u32,
    dir: Option<(u32, u32)>,
    name: Cow<'v, [u8]>,
}

impl Item<'_> {
    /// Where it lies, in the scan's ids, for a view whose id 0 is the
    /// scan's `base`.
    fn placed(&self, base: u32) -> Placed {
        Placed {
            id: self.id.saturating_add(base),
            parent: Some(self.parent.saturating_add(base)),
            dir: self
                .dir
                .map(|(end, last)| (end.saturating_add(base), last.saturating_add(base))),
        }
    }
}

/// The entries the pass reads, in id order: every directory, and the files
/// whose name is one of those it looks for. A file's only part in the pass
/// is to tell its directory that it holds a tag or a marker, so the other
/// files change nothing. A saved scan's entries are read from its two tables
/// apart and merged, so that the other files' rows are never read whole; the
/// arena's are every entry.
enum Entries<'v, V: TreeView + ?Sized> {
    /// Every id, its node and name, the files not looked for passed over.
    Every {
        view: &'v V,
        /// The id read next; `None` past the last.
        next: Option<u32>,
        last: u32,
        wanted: &'v [&'v [u8]],
    },
    /// A saved scan's directories and files looked for.
    Saved(Box<Saved<'v>>),
}

/// A saved scan's directories, and its files looked for, by id, each
/// table's next row held. The files are read no further than the
/// directories have been, so that the files of a cache passed over are not
/// read, as the walk does not read them.
struct Saved<'v> {
    /// The view's id 0 in the scan.
    base: u32,
    dirs: Paged<'v, DirRow>,
    files: Paged<'v, FileRow>,
    dir: Option<DirRow>,
    file: Option<FileRow>,
}

impl<'v, V: TreeView + ?Sized> Entries<'v, V> {
    /// The entries of `view` from its root to `last`, the files among them
    /// only those named in `wanted`.
    fn new(view: &'v V, last: u32, wanted: &'v [&'v [u8]]) -> Entries<'v, V> {
        if let Some((index, base)) = view.as_index() {
            let end = base.saturating_add(last);
            // One range of ids: held to the layout first. Past a failed
            // read, the walk reads nothing.
            index.hold_subtree(base);
            if index.failed() {
                return Entries::Every {
                    view,
                    next: None,
                    last,
                    wanted,
                };
            }
            if let Some(files) = index.files_named(base, end, wanted) {
                let mut dirs = index.dirs_in(base, end);
                return Entries::Saved(Box::new(Saved {
                    base,
                    dir: dirs.next(),
                    file: None,
                    dirs,
                    files,
                }));
            }
        }
        Entries::Every {
            view,
            next: Some(0),
            last,
            wanted,
        }
    }

    /// The next entry, in id order.
    fn next(&mut self) -> Option<Item<'v>> {
        match self {
            Entries::Every {
                view,
                next,
                last,
                wanted,
            } => {
                while let Some(id) = next.filter(|id| id <= last) {
                    if failed(*view) {
                        break;
                    }
                    *next = id.checked_add(1);
                    let node = view.node(id);
                    let name = view.name(id);
                    let parent = node.parent;
                    if node.is_dir() {
                        let dir = Some((node.files_end, node.last_id));
                        return Some(Item {
                            id,
                            parent,
                            dir,
                            name,
                        });
                    }
                    if wanted.contains(&&*name) {
                        let dir = None;
                        return Some(Item {
                            id,
                            parent,
                            dir,
                            name,
                        });
                    }
                }
                *next = None;
                None
            }
            Entries::Saved(saved) => saved.next(),
        }
    }

    /// Passes over the entries before id `id`.
    fn skip_to(&mut self, id: u32) {
        match self {
            Entries::Every { next, .. } => *next = next.map(|n| n.max(id)),
            Entries::Saved(saved) => saved.skip_to(id),
        }
    }
}

impl<'v> Saved<'v> {
    /// The next entry, in the view's ids; a directory before a file of the
    /// same id, which only a damaged index holds.
    fn next(&mut self) -> Option<Item<'v>> {
        if self.file.is_none() {
            // Up to the last directory read; to the end once every one is.
            let upto = self
                .dir
                .as_ref()
                .map_or(u32::MAX, |d| self.dirs.reach().unwrap_or(d.id));
            self.file = self.files.next_upto(upto);
        }
        let take_dir = match (&self.dir, &self.file) {
            (Some(d), Some(f)) => d.id <= f.id,
            (Some(_), None) => true,
            (None, _) => false,
        };
        let base = self.base;
        if take_dir {
            let row = std::mem::replace(&mut self.dir, self.dirs.next())?;
            let ids = (row.files_end, row.last_id);
            Some(Item {
                id: row.id.saturating_sub(base),
                parent: row.parent.saturating_sub(base),
                dir: Some((ids.0.saturating_sub(base), ids.1.saturating_sub(base))),
                name: Cow::Owned(row.name),
            })
        } else {
            let row = self.file.take()?;
            Some(Item {
                id: row.id.saturating_sub(base),
                parent: row.parent.saturating_sub(base),
                dir: None,
                name: Cow::Owned(row.name),
            })
        }
    }

    /// Passes over the entries before the view's id `id`.
    fn skip_to(&mut self, id: u32) {
        let id = self.base.saturating_add(id);
        if self.dir.as_ref().is_some_and(|d| d.id < id) {
            self.dirs.skip_to(id);
            self.dir = self.dirs.next();
        }
        if self.file.as_ref().is_none_or(|f| f.id < id) {
            self.file = None;
            self.files.skip_to(id);
        }
    }
}

/// The rows that stand: every confirmed cache, and each unconfirmed row
/// that no confirmed cache inside it set aside, unless it is inside
/// another such row, of which it is part.
fn standing(found: Vec<Found>) -> Vec<Found> {
    let stands = |f: &Found| f.confirmed || !f.dropped;
    let kept: Vec<bool> = found
        .iter()
        .map(|f| {
            let mut at = f.loose_parent;
            let mut inside = false;
            while let Some(p) = at {
                inside |= stands(&found[p]);
                at = found[p].loose_parent;
            }
            stands(f) && (f.confirmed || !inside)
        })
        .collect();
    found
        .into_iter()
        .zip(kept)
        .filter_map(|(f, keep)| keep.then_some(f))
        .collect()
}

/// The directories above the root, and which markers each holds, asked
/// once each.
struct Above<'a> {
    /// The root's ancestors, by their number of components: `dirs[k]` has
    /// `k`; the root has `dirs.len()`.
    dirs: Vec<&'a Path>,
    holds: &'a dyn Fn(&Path, &str) -> bool,
    asked: BTreeMap<(usize, String), bool>,
}

impl<'a> Above<'a> {
    fn new(root: &'a Path, holds: &'a dyn Fn(&Path, &str) -> bool) -> Above<'a> {
        let mut dirs: Vec<&Path> = root.ancestors().skip(1).collect();
        dirs.reverse();
        Above {
            dirs,
            holds,
            asked: BTreeMap::new(),
        }
    }

    /// Whether the ancestor of the root with `k` components holds `marker`.
    fn holds(&mut self, k: usize, marker: &str) -> bool {
        let Some(dir) = self.dirs.get(k) else {
            return false;
        };
        match self.asked.entry((k, marker.to_owned())) {
            Entry::Occupied(e) => *e.get(),
            Entry::Vacant(e) => *e.insert((self.holds)(dir, marker)),
        }
    }
}

impl Judge<'_> {
    /// The cache `dir` is, if any, given the directories `outer` open above
    /// it and its path: the rule that takes it; or, under `loose` and
    /// outside another unconfirmed row's judging, the first rule its name
    /// matches.
    fn judge(
        &mut self,
        view: &(impl TreeView + ?Sized),
        dir: &Open,
        outer: &[Open],
        path: &[u8],
    ) -> Option<Found> {
        // A table's names may take long to match (P5-SEC-08): a stopped
        // call, whose answer has gone, matches no more of them. Each rule's
        // own name stops too (`CacheRule::name_matches`).
        if crate::live::cancelled() {
            return None;
        }
        // The root's name as the view gives it; any other's is the end of
        // its path.
        let name = if dir.id == 0 {
            view.name(0)
        } else {
            Cow::Borrowed(path.get(dir.name_at..).unwrap_or_default())
        };
        let named = self
            .names
            .as_ref()
            .is_none_or(|set| set.is_match(String::from_utf8_lossy(&name).as_bytes()));
        if !named && !dir.tag {
            return None;
        }
        let holds_tag = dir.tag && crate::live::cachedir_tag(Path::new(OsStr::from_bytes(path)));
        let components: Vec<&[u8]> = path
            .split(|&b| b == b'/')
            .filter(|c| !c.is_empty())
            .collect();
        // An ancestor with k components is open when k reaches the root's.
        let root_len = self.above.dirs.len();
        let markers = &self.markers;
        let above = &mut self.above;
        let holds = |k: usize, marker: &str| match k.checked_sub(root_len) {
            Some(j) => outer
                .get(j)
                .is_some_and(|o| o.markers.iter().any(|&i| markers.get(i) == Some(&marker))),
            None => above.holds(k, marker),
        };
        let found = |rule: &crate::rules::CacheRule, project, confirmed| Found {
            id: dir.id,
            rule: rule.name.clone().unwrap_or_else(|| TAG_RULE.to_owned()),
            regenerable_by: rule.regenerable_by.as_str(),
            project,
            confirmed,
            cachedir_tag: holds_tag,
            loose_parent: outer.last().and_then(|o| o.loose),
            dropped: false,
        };
        if let Some((rule, at)) = self.q.caches.taking(&components, holds, holds_tag) {
            // The marker's directory is one the rule asked of: open above
            // this one, or above the root.
            let project = at.and_then(|k| match k.checked_sub(root_len) {
                Some(j) => outer.get(j).map(|o| Project::Inside(o.id)),
                None => Some(Project::Above(k)),
            });
            return Some(found(rule, project, true));
        }
        if !self.q.loose || !named {
            return None;
        }
        let rule = self
            .q
            .caches
            .named(components.last().copied().unwrap_or_default())
            .next()?;
        Some(found(rule, None, false))
    }
}

#[cfg(test)]
mod tests;
