//! `explain`: facts about one path, each with where it came from, and how
//! sure they are; never a verdict.
//!
//! From a saved scan: the entry's row; `nlink` and `links_outside_subtree`
//! from `hardlinks` and `shared_members` (the links of the path's inodes
//! that lie outside it); the clone facts from `clones` and
//! `shared_members`; `freeable_now_bytes`, the bytes deleting the path
//! frees now (its total less the bytes a link or clone member outside it
//! keeps, and less its dataless files', whose content is in the cloud, not on
//! the disk); `regenerable_by` from the cache rules with their markers in the
//! path's ancestors, and a valid `CACHEDIR.TAG`; git's facts. A path no
//! saved scan holds is answered from a fresh `stat`, with low confidence.
//!
//! `confidence` is `high` when every fact is exact and any rule matched with
//! its marker; `medium` for a bound rather than an exact figure, a cache
//! name without its marker, or a path below a sparse index's directory
//! entry (git's `tracked_inside` there needs a tree this does not read);
//! `low` for a fresh `stat`, or a git lookup that failed.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::ops::ControlFlow;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use duscope_walk::{EntryStat, Extents, Flags, Kind};

use super::{TreeView, abs_path, flag_names, kind_name, timegrammar::iso8601};
use crate::CoreError;
use crate::envelope::{Explain, ExplainGit, name_fields, path_fields};
use crate::git;
use crate::index::reader::not_a_name;
use crate::index::writer::{EXCLUDED, EXCLUDED_CACHE};
use crate::index::{Index, LATER_LINK};
use crate::rules::Caches;

/// What `explain` reads besides the scan: the cache rules, and the
/// environment git's global ignore file is found through.
pub struct ExplainQuery<'a> {
    /// The cache rules, the user's merged over the vendored ones.
    pub caches: &'a Caches,
    /// Reads a variable.
    pub env: &'a dyn Fn(&str) -> Option<OsString>,
}

impl std::fmt::Debug for ExplainQuery<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExplainQuery").finish_non_exhaustive()
    }
}

/// The facts of entry `id` of `index`.
pub fn explain(index: &Index, id: u32, q: &ExplainQuery<'_>) -> Result<Explain, CoreError> {
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    let node = index.node(id);
    // A directory's facts are its subtree's: its ids held to the layout
    // first, as every read of a range of ids holds them (`Index::hold_subtree`).
    if node.is_dir() {
        index.held_subtree(id)?;
    }
    // Clone facts where the scan recorded clone ids: it counted clones (the
    // default), on a filesystem that has them (APFS). Elsewhere it does not
    // know, rather than knows none.
    let options: serde_json::Value =
        serde_json::from_str(&index.meta().options).unwrap_or_default();
    let clones = !index.meta().clones_unavailable && options["clones"].as_bool() != Some(false);
    let path_bytes = abs_path(index, id);
    let path = PathBuf::from(OsStr::from_bytes(&path_bytes));
    let (name, name_raw) = name_fields(&index.name(id));
    let table = if node.is_dir() { "dirs" } else { "files" };
    let (uid, gid): (Option<u32>, Option<u32>) = index
        .db()
        .query_row(
            &format!("SELECT uid, gid FROM {table} WHERE id = ?1"),
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(corrupt)?;
    let mut evidence = vec![format!(
        "index: scan {}, {table} row {id}",
        index.meta().scan_id
    )];
    let shared = Shared::read(index, id, node.last_id).map_err(corrupt)?;
    if shared.links_outside > 0 || !shared.link_groups.is_empty() {
        evidence.push(format!(
            "hardlinks: links outside the path {}, of inodes under it {}",
            shared.links_outside,
            shared.link_groups.len()
        ));
    }
    if !shared.clone_groups.is_empty() {
        evidence.push(format!(
            "clones: members outside the path {}, of clone groups under it {} \
             (members outside the scan are not known)",
            shared.clone_outside,
            shared.clone_groups.len()
        ));
    }
    let excluded = excluded_bytes(index, id, node.last_id).map_err(corrupt)?;
    let (freeable, freeable_kind) = freeable(index, &node, &shared, excluded, &mut evidence);
    let cache = node.is_dir().then(|| {
        cache_facts(q.caches, &path, |dir, marker| {
            holds_file(index, dir, marker)
        })
    });
    let (regenerable_by, cachedir_tag, cache_medium) = cache.unwrap_or((None, false, false));
    if let Some(cache) = cache_evidence(q.caches, &path, regenerable_by, cachedir_tag) {
        evidence.push(cache);
    }
    let (repository, git_said) = git_facts(&path, node.is_dir(), q, &mut evidence);
    // A directory the scan listed but did not enter holds nothing in the
    // index: what is under it, and so what deleting it frees, is unknown.
    let entered = !node.is_dir() || index.entered(id);
    if !entered {
        evidence.push(
            "dirs: the scan listed this directory but did not enter it (an exclude, an \
             unreadable directory or a mount it did not cross)"
                .to_owned(),
        );
    }
    let unknown = index.failure().is_some() || !entered;
    let confidence = confidence(git_said, unknown, freeable_kind != "exact" || cache_medium);
    let (path_text, path_raw) = path_fields(&path_bytes);
    Ok(Explain {
        path: path_text,
        path_bytes,
        name,
        name_raw,
        kind: kind_name(node.kind),
        apparent_bytes: node.apparent,
        allocated_bytes: node.allocated,
        file_count: node.is_dir().then_some(node.file_count),
        dir_count: node.is_dir().then_some(node.dir_count),
        mtime: iso8601(node.mtime_ns),
        ctime: node.ctime().map(iso8601),
        atime: node.atime_ns.map(iso8601),
        btime: node.btime_ns.map(iso8601),
        mode: node.mode,
        uid,
        gid,
        nlink: node.links().map(u64::from),
        links_outside_subtree: Some(shared.links_outside),
        is_clone: (clones && !node.is_dir()).then_some(shared.own_clone.is_some()),
        clone_group_size: shared.own_clone,
        clone_members_outside: clones.then_some(shared.clone_outside),
        freeable_now_bytes: entered.then_some(freeable),
        freeable_kind: entered.then_some(freeable_kind),
        regenerable_by,
        cachedir_tag,
        git: repository,
        flags: flag_names(&node),
        confidence,
        evidence,
        handle: None,
        path_raw,
    })
}

/// The bytes deleting `node` frees now, and how exact that is: its total,
/// with the `excluded` bytes of the directories under it the excludes kept
/// the scan out of ([`excluded_bytes`]), less what a link or clone member
/// outside it keeps (the bytes of each such group charged under it) and
/// less what its dataless files hold, cloud placeholders whose deletion
/// frees nothing on this disk (a dataless file frees 0); an upper bound
/// where blocks may be shared without a clone id or a directory under it
/// could not be read, a lower bound where a link or member lies outside.
fn freeable(
    index: &Index,
    node: &super::Node,
    shared: &Shared,
    excluded: u64,
    evidence: &mut Vec<String>,
) -> (u64, &'static str) {
    let dataless = index.dataless(node.id);
    let total = if node.is_dir() {
        node.allocated
            .saturating_add(excluded)
            .saturating_sub(dataless.allocated)
    } else if node.charged && !node.flags.contains(Flags::DATALESS) {
        node.allocated
    } else {
        0
    };
    if dataless.files > 0 {
        evidence.push(if node.is_dir() {
            format!(
                "dataless: {} files under the path are cloud placeholders, {} bytes logical, \
                 {} on disk; deleting them frees nothing here",
                dataless.files, dataless.apparent, dataless.allocated
            )
        } else {
            format!(
                "dataless: a cloud placeholder, {} bytes logical, whose content is not on \
                 this disk; deleting it frees nothing here",
                dataless.apparent
            )
        });
    }
    let kept: u64 = shared
        .kept
        .iter()
        .map(|&first| index.node(first).allocated)
        .sum();
    let unreadable = index.unreadable_dirs(node.id, node.last_id);
    // Blocks shared with no clone id to say with which, or a clone member
    // that no longer shares every block: what it frees is less than its size.
    let may_share = node.flags.contains(Flags::MAY_SHARE)
        && (shared.own_clone.is_none() || !node.flags.contains(Flags::SHARES_ALL));
    let kind = if node.upper_bound || unreadable > 0 || may_share {
        "upper_bound"
    } else if shared.links_outside > 0 || shared.clone_outside > 0 {
        "lower_bound"
    } else {
        "exact"
    };
    if unreadable > 0 {
        evidence.push(format!(
            "dirs: {unreadable} unreadable directories under the path"
        ));
    }
    (total.saturating_sub(kept), kind)
}

/// The bytes on disk of the directories with ids from `first` to `last`
/// (none in a file's) that the excludes kept the scan out of (an exclude,
/// a cache rule, a container): their own blocks, which the totals of the
/// directories holding them leave out, as `du --exclude` does, and which
/// deleting those directories frees. What lies under them the scan never
/// read. An excluded directory's total is 0 in every index this build
/// opens (`index_version` 2.2 and later); one an earlier release wrote,
/// whose totals counted these blocks already, is of another major and
/// never read.
pub(crate) fn excluded_bytes(index: &Index, first: u32, last: u32) -> rusqlite::Result<u64> {
    // The mask as the partial index `dirs_excluded` spells it, so the
    // database reads that index, empty where the scan excluded nothing,
    // rather than every row in the range. The scan's `excluded_count` is not
    // asked first: the rows are what the totals were rolled up from.
    const _: () = assert!(EXCLUDED | EXCLUDED_CACHE == 3072);
    index
        .db()
        .query_row(
            "SELECT COALESCE(SUM(MAX(allocated - cum_allocated, 0)), 0) FROM dirs \
             WHERE flags & 3072 != 0 AND id BETWEEN ?1 AND ?2",
            [first, last],
            |row| row.get::<_, i64>(0),
        )
        .map(|bytes| u64::try_from(bytes).unwrap_or(0))
}

/// The facts of `path`, which no saved scan holds, from a fresh `stat`: its
/// own size and times, never a subtree's; low confidence.
///
/// # Errors
///
/// [`CoreError::ScanNotFound`] where nothing is at `path` (or a file stands
/// where a directory on the way would); [`CoreError::PathUnreadable`] where
/// the `stat` fails otherwise, permission denied among them.
pub fn explain_unindexed(path: &Path, q: &ExplainQuery<'_>) -> Result<Explain, CoreError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
            CoreError::ScanNotFound(format!("{} does not exist", path.display()))
        }
        _ => CoreError::PathUnreadable {
            path: path.to_owned(),
            source: e,
        },
    })?;
    Ok(explain_stat(path, &EntryStat::from_metadata(&meta), q))
}

/// The facts of `path`, which no saved scan holds, from `stat`, read of it
/// just now without following a link: [`explain_unindexed`]'s, for a caller
/// that read the entry itself, through descriptors
/// ([`duscope_walk::CheckedDir::stat`]), as `explain` run for an MCP tool
/// does.
pub fn explain_stat(path: &Path, stat: &EntryStat, q: &ExplainQuery<'_>) -> Explain {
    let kind = match stat.kind {
        Kind::Dir => "dir",
        Kind::File => "file",
        Kind::Symlink => "symlink",
        _ => "other",
    };
    let is_dir = stat.kind == Kind::Dir;
    let name_bytes = path.file_name().unwrap_or(path.as_os_str()).as_bytes();
    let (name, name_raw) = name_fields(name_bytes);
    let mut evidence = vec!["stat: no saved scan holds the path".to_owned()];
    let nlink = stat.nlink;
    let allocated = stat.blocks.saturating_mul(512);
    // One link, its bytes are its own unless it is a clone, which a stat
    // cannot tell: an upper bound. More links: they keep the bytes.
    let (freeable, freeable_kind) = if is_dir {
        (None, None)
    } else if nlink > 1 {
        (Some(0), Some("lower_bound"))
    } else {
        (Some(allocated), Some("upper_bound"))
    };
    let (regenerable_by, cachedir_tag, _) = if is_dir {
        cache_facts(q.caches, path, fs_holds_file)
    } else {
        (None, false, false)
    };
    if let Some(cache) = cache_evidence(q.caches, path, regenerable_by, cachedir_tag) {
        evidence.push(cache);
    }
    let (git, _) = git_facts(path, is_dir, q, &mut evidence);
    let path_bytes = path.as_os_str().as_bytes().to_vec();
    let (path_text, path_raw) = path_fields(&path_bytes);
    Explain {
        path: path_text,
        path_bytes,
        name,
        name_raw,
        kind,
        apparent_bytes: stat.size,
        allocated_bytes: allocated,
        file_count: None,
        dir_count: None,
        mtime: iso8601(stat.mtime_ns),
        ctime: Some(iso8601(stat.ctime_ns)),
        atime: Some(iso8601(stat.atime_ns)),
        btime: stat.btime_ns.map(iso8601),
        mode: Some(stat.mode),
        uid: Some(stat.uid),
        gid: Some(stat.gid),
        nlink: (!is_dir).then_some(nlink),
        links_outside_subtree: (!is_dir).then_some(nlink.saturating_sub(1)),
        is_clone: None,
        clone_group_size: None,
        clone_members_outside: None,
        freeable_now_bytes: freeable,
        freeable_kind,
        regenerable_by,
        cachedir_tag,
        git,
        flags: Vec::new(),
        confidence: "low",
        evidence,
        handle: None,
        path_raw,
    }
}

/// What `explain --clones` adds where the scan recorded no clone ids (a
/// Linux scan): the extents of the regular files at or under `path`, read
/// now with read access only ([`duscope_walk::extents`]: btrfs and XFS
/// reflinks, deduplicated ranges and snapshots' data, as
/// `FIEMAP_EXTENT_SHARED` marks them). `index` lists the files under a
/// directory, each inode once, and each is read as its row is: a system
/// that reads no extent map (macOS) answers at the first. Without an
/// index, only a file is read. A file with shared extents `is_clone`; the
/// clone group's size and its members outside the path stay null, since
/// the map does not say with whom an extent is shared. What deleting the
/// path frees loses the shared bytes, as a lower bound, where it was exact
/// or a lower bound; where a file could not be read it is an upper bound.
/// A path the scan recorded is read only as it was: through no symbolic
/// link put in place of one of its directories since, and only if it is
/// still a regular file. Where the scan recorded clone ids (APFS) their
/// facts stand and nothing is read.
///
/// # Errors
///
/// [`CoreError::IndexCorrupt`] where a row of the files under the path
/// cannot be read, or holds a name longer than 1,024 bytes.
pub fn shared_extents(
    index: Option<&Index>,
    id: u32,
    path: &Path,
    facts: &mut Explain,
) -> Result<(), CoreError> {
    shared_extents_by(index, id, path, facts, duscope_walk::extents)
}

/// [`shared_extents`], each file's extents read by `read`.
fn shared_extents_by(
    index: Option<&Index>,
    id: u32,
    path: &Path,
    facts: &mut Explain,
    mut read: impl FnMut(&Path) -> std::io::Result<Option<Extents>>,
) -> Result<(), CoreError> {
    if facts.clone_members_outside.is_some() {
        return Ok(());
    }
    let mut tally = Tally::default();
    let all = match index {
        Some(index) if facts.kind == "dir" => files_under(index, id, |file, allocated| {
            tally.add(read(file), allocated)
        })?,
        _ if facts.kind == "file" => tally.add(read(path), facts.allocated_bytes),
        _ if facts.kind == "dir" => {
            facts.evidence.push(
                "clones: no saved scan lists the files under the path, so none was read".to_owned(),
            );
            return Ok(());
        }
        // A link, a FIFO, a socket or a device: no extents of its own.
        _ => {
            facts
                .evidence
                .push("clones: not a regular file, so no extent map was read".to_owned());
            return Ok(());
        }
    };
    if all.is_break() {
        facts.evidence.push(
            "clones: this system reads no extent map; the scan recorded no clone ids".to_owned(),
        );
        return Ok(());
    }
    let Tally {
        read,
        sharing,
        shared,
        failed,
        no_map,
    } = tally;
    if facts.kind == "file" && read == 1 {
        facts.is_clone = Some(sharing == 1);
    }
    let mut line = format!(
        "fiemap: {sharing} of {read} files read now share {shared} bytes of extents with \
         other files or snapshots (with which, the map does not say)"
    );
    if no_map > 0 {
        let _ = write!(
            line,
            "; {no_map} on a filesystem whose extent map is not read"
        );
    }
    if failed > 0 {
        let _ = write!(line, "; {failed} could not be read");
    }
    facts.evidence.push(line);
    match (facts.freeable_now_bytes.as_mut(), facts.freeable_kind) {
        (Some(_), Some(_)) if failed + no_map > 0 => facts.freeable_kind = Some("upper_bound"),
        (Some(bytes), Some("exact" | "lower_bound")) if shared > 0 => {
            *bytes = bytes.saturating_sub(shared);
            facts.freeable_kind = Some("lower_bound");
        }
        _ => {}
    }
    if facts.confidence == "high" && facts.freeable_kind.is_some_and(|k| k != "exact") {
        facts.confidence = "medium";
    }
    Ok(())
}

/// What the extents of the files read so far say.
#[derive(Debug, Default)]
struct Tally {
    /// Files whose map was read.
    read: u64,
    /// Of those, the files with shared extents.
    sharing: u64,
    /// Their shared bytes, each file's at most its bytes on disk.
    shared: u64,
    /// Files that could not be read.
    failed: u64,
    /// Files on a filesystem whose map is not read.
    no_map: u64,
}

impl Tally {
    /// Counts a file of `allocated` bytes whose extents read as `extents`;
    /// stops where the system reads no extent map, for no file's will be.
    fn add(
        &mut self,
        extents: std::io::Result<Option<Extents>>,
        allocated: u64,
    ) -> ControlFlow<()> {
        match extents {
            Ok(Some(extents)) => {
                self.read += 1;
                if extents.shared > 0 {
                    self.sharing += 1;
                    self.shared += extents.shared.min(allocated);
                }
            }
            Ok(None) => return ControlFlow::Break(()),
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => self.no_map += 1,
            Err(_) => self.failed += 1,
        }
        ControlFlow::Continue(())
    }
}

/// The longest name a `files` row may hold, in bytes. An honest name is
/// at most 255 bytes on Linux, and 765 on macOS, where a filesystem counts
/// 255 UTF-16 units; a longer one is a saved scan's damage, refused. It is
/// the bound P5-SEC-11 puts on every name the index reader decodes: when
/// both are in, this is the reader's constant. Keep the check below as it
/// is then, against the constant for every row, not `name_fits`, which
/// lets row 0 of every table pass.
const NAME_BYTES: usize = 1024;

/// Hands `each` the regular files with ids `id ..= last_id` of `index`, in
/// id order, each inode once (a later link left out), by path, with its
/// bytes on disk: each before the next row is read, until `each` breaks,
/// which is what this returns.
///
/// A file's path is its directory's, then its name, and a directory's path
/// is built from the last one. The read keeps the directories from `id`
/// down to the last file's, each with the length of its path; for a new
/// directory it walks up to one of those, lets the ones below it go, and
/// appends the names on the way back down. The writer numbers a directory
/// before its files, its files `dir + 1 ..= files_end` before its
/// subdirectories, and each subtree whole, so the directories a file lies
/// under are the kept ones and some that come after the last file read.
/// The read copies each directory's name once, and holds one path, two
/// numbers for each level and one row, whatever the subtree holds. A row
/// out of that order, which no writer makes, is refused, so a saved scan
/// cannot make the read climb to the same directories again and again.
///
/// # Errors
///
/// [`CoreError::IndexCorrupt`] where a row cannot be read, holds a name
/// longer than [`NAME_BYTES`] or no name a directory lists
/// ([`not_a_name`]), or lies where no writer puts it: its
/// directory not before it, the row past its directory's `files_end`, or
/// its directory outside `id`'s subtree or under a directory the rows
/// before it have left.
fn files_under(
    index: &Index,
    id: u32,
    mut each: impl FnMut(&Path, u64) -> ControlFlow<()>,
) -> Result<ControlFlow<()>, CoreError> {
    // The clones' own refusals of what a row holds, which no budget stopped.
    let corrupt = |message: String| CoreError::IndexCorrupt {
        file: index.file().display().to_string(),
        message,
        budget_cut: false,
    };
    let last = index.node(id).last_id;
    let mut stmt = index
        .db()
        .prepare(&format!(
            "SELECT id, parent_id, name, allocated FROM files \
             WHERE id BETWEEN ?1 AND ?2 AND kind = 'file' AND flags & {LATER_LINK} = 0 \
             ORDER BY id"
        ))
        .map_err(|e| index.corrupt(&e))?;
    let mut rows = stmt.query([id, last]).map_err(|e| index.corrupt(&e))?;
    // The path of the file last read, built from the last directory's.
    let mut paths = DirPath::new(index, id);
    // The last file's directory, that directory's `files_end`, and the last
    // row read (`id` before the first).
    let (mut dir, mut files_end, mut read) = (None, id, id);
    while let Some(row) = rows.next().map_err(|e| index.corrupt(&e))? {
        #[cfg(test)]
        tests::ROWS.set(tests::ROWS.get() + 1);
        let (file, parent, name, allocated) = file_row(row).map_err(|e| index.corrupt(&e))?;
        if name.len() > NAME_BYTES {
            return Err(corrupt(format!(
                "files row {file} holds a name of {} bytes, past the {NAME_BYTES} a name may hold",
                name.len()
            )));
        }
        if let Some(why) = not_a_name(name) {
            return Err(corrupt(format!("files row {file}: its name {why}")));
        }
        if parent >= file {
            return Err(corrupt(format!(
                "files row {file}: its parent_id {parent} is not below its id"
            )));
        }
        if dir != Some(parent) {
            let entered = paths.enter(index, parent, read);
            files_end = index.node(parent).files_end;
            // From a row the reader refuses on, it reads every entry as
            // empty, the root's child: the row it refused is the answer,
            // with whether a budget cut to the pages the file holds stopped
            // the read.
            if let Some(message) = index.failure() {
                return Err(CoreError::IndexCorrupt {
                    file: index.file().display().to_string(),
                    message,
                    budget_cut: index.budget_cut(),
                });
            }
            entered.map_err(|at| {
                corrupt(match at {
                    at if at < id => format!(
                        "files row {file}: its parent_id {parent} lies outside the subtree of \
                         entry {id}, ids {id} to {last}"
                    ),
                    at if at == parent => format!(
                        "files row {file}: its parent_id {parent} names a directory the rows \
                         before it have left"
                    ),
                    at => format!(
                        "files row {file}: its parent_id {parent} lies under dirs row {at}, \
                         which the rows before it have left"
                    ),
                })
            })?;
            dir = Some(parent);
        }
        if file > files_end {
            return Err(corrupt(format!(
                "files row {file}: it is a file past its parent's files_end, {files_end}"
            )));
        }
        if each(paths.file(name), allocated).is_break() {
            return Ok(ControlFlow::Break(()));
        }
        read = file;
    }
    Ok(ControlFlow::Continue(()))
}

/// A `files` row as [`files_under`] reads it: its id, its directory's, its
/// name and its bytes on disk.
fn file_row<'r>(row: &'r rusqlite::Row<'_>) -> rusqlite::Result<(u32, u32, &'r [u8], u64)> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get_ref(2)?.as_blob()?,
        u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
    ))
}

/// The path [`files_under`] hands on: a directory's, built from the last
/// one, then a file's name.
struct DirPath {
    /// The directory's path, then the name of the file last named.
    path: Vec<u8>,
    /// The directories from the first down to the one entered last, ids
    /// rising, each with the length of its path in `path`.
    kept: Vec<(u32, usize)>,
}

impl DirPath {
    /// Directory `id` of `index`, its path read whole.
    fn new(index: &Index, id: u32) -> Self {
        let path = abs_path(index, id);
        let kept = vec![(id, path.len())];
        Self { path, kept }
    }

    /// Makes the path directory `dir`'s: walks up from `dir` through the
    /// directories after `read`, the last row read, to one it keeps, lets
    /// the ones below that go, and appends the names on the way back down.
    /// `Err` holds the directory, at or before `read`, where the walk met
    /// none it keeps.
    fn enter(&mut self, index: &Index, dir: u32, read: u32) -> Result<(), u32> {
        let fresh = self.kept.len();
        let mut at = dir;
        // Each step goes to a lower id, so the walk ends: the reader holds
        // every entry's parent but the root's below it (`dir_ids`,
        // `file_ids`), and reads an entry it cannot read as empty, its
        // parent the root. The walk never steps up from the root itself.
        while at > read {
            self.kept.push((at, 0));
            at = index.node(at).parent;
        }
        let meet = self.kept[..fresh]
            .iter()
            .rposition(|&(id, _)| id == at)
            .ok_or(at)?;
        self.kept.drain(meet + 1..fresh);
        self.kept[meet + 1..].reverse();
        self.path.truncate(self.kept[meet].1);
        for (id, len) in &mut self.kept[meet + 1..] {
            if !self.path.ends_with(b"/") {
                self.path.push(b'/');
            }
            self.path.extend_from_slice(&index.name(*id));
            *len = self.path.len();
            #[cfg(test)]
            super::tests::PATH_NAMES.set(super::tests::PATH_NAMES.get() + 1);
        }
        Ok(())
    }

    /// The path of the file `name` in the directory entered last.
    fn file(&mut self, name: &[u8]) -> &Path {
        self.path
            .truncate(self.kept.last().map_or(0, |&(_, len)| len));
        if !self.path.ends_with(b"/") {
            self.path.push(b'/');
        }
        self.path.extend_from_slice(name);
        #[cfg(test)]
        tests::PATH_BYTES.set(tests::PATH_BYTES.get().max(self.path.len()));
        Path::new(OsStr::from_bytes(&self.path))
    }
}

/// The hard-link and clone groups of the files with ids `first ..= last`.
#[derive(Debug, Default)]
struct Shared {
    /// Each link group under the path: its first id, and its links under it.
    link_groups: BTreeMap<u32, u64>,
    /// Each clone group under the path: its first id, and its members under
    /// it.
    clone_groups: BTreeMap<u32, u64>,
    /// Links of those inodes outside the path.
    links_outside: u64,
    /// Members of those clone groups outside the path.
    clone_outside: u64,
    /// The size of the clone group of the entry itself, when it is a file
    /// in one.
    own_clone: Option<u64>,
    /// The groups' first ids under the path whose bytes an outside link or
    /// member keeps.
    kept: BTreeSet<u32>,
}

impl Shared {
    fn read(index: &Index, first: u32, last: u32) -> rusqlite::Result<Shared> {
        let db = index.db();
        let mut shared = Shared::default();
        let mut stmt = db.prepare(
            "SELECT link_first, clone_first FROM shared_members WHERE id BETWEEN ?1 AND ?2",
        )?;
        let rows = stmt.query_map([first, last], |row| {
            Ok((row.get::<_, Option<u32>>(0)?, row.get::<_, Option<u32>>(1)?))
        })?;
        for row in rows {
            let (link, clone) = row?;
            if let Some(g) = link {
                *shared.link_groups.entry(g).or_default() += 1;
            }
            if let Some(g) = clone {
                *shared.clone_groups.entry(g).or_default() += 1;
            }
        }
        let inside = |id: u32| (first..=last).contains(&id);
        // Each group's whole size in one pass over each table: the links an
        // inode has, and the members a clone group has in the scan.
        let links: BTreeMap<u32, u64> = db
            .prepare(
                "SELECT first_id, nlink FROM hardlinks WHERE first_id IN \
                 (SELECT link_first FROM shared_members WHERE id BETWEEN ?1 AND ?2)",
            )?
            .query_map([first, last], |row| {
                Ok((
                    row.get(0)?,
                    u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for (&g, &n) in &shared.link_groups {
            let outside = links.get(&g).copied().unwrap_or(0).saturating_sub(n);
            shared.links_outside += outside;
            if outside > 0 && inside(g) {
                shared.kept.insert(g);
            }
        }
        let sizes: BTreeMap<u32, u64> = db
            .prepare(
                "SELECT clone_first, COUNT(*) FROM shared_members WHERE clone_first IN \
                 (SELECT clone_first FROM shared_members WHERE id BETWEEN ?1 AND ?2) \
                 GROUP BY clone_first",
            )?
            .query_map([first, last], |row| {
                Ok((
                    row.get(0)?,
                    u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for (&g, &n) in &shared.clone_groups {
            let members = sizes.get(&g).copied().unwrap_or(n);
            let outside = members.saturating_sub(n);
            shared.clone_outside += outside;
            if outside > 0 && inside(g) {
                shared.kept.insert(g);
            }
            if first == last {
                shared.own_clone = Some(members);
            }
        }
        Ok(shared)
    }
}

/// Whether the directory at `dir` holds an entry `name` that is not a
/// directory, as a scan would list it: a symbolic link counts and is not
/// followed. For an MCP tool call, read through descriptors
/// ([`crate::live::holds_file`]), and only where `asks` lets it.
pub fn fs_holds_file(dir: &Path, name: &str) -> bool {
    asks(dir, name) && crate::live::holds_file(dir, name)
}

/// Whether the directory at `dir` holds a file named `marker`, read from
/// the index where the scan holds `dir`, from the filesystem above its
/// root. For an MCP tool call, only where `asks` lets it, whichever
/// answers.
pub fn holds_file(index: &Index, dir: &Path, marker: &str) -> bool {
    if !asks(dir, marker) {
        return false;
    }
    match crate::resolve::resolve_in_index(index, dir) {
        Some(_) => crate::resolve::resolve_in_index(index, &dir.join(marker))
            .is_some_and(|id| !index.node(id).is_dir()),
        None => fs_holds_file(dir, marker),
    }
}

/// Whether a marker lookup asks `dir` whether it holds `name`. In an MCP
/// tool call a directory outside the roots is asked only for a vendored
/// rule's marker. A client that writes within the roots may have written the
/// rules that name any other (a configuration there, or a table there that
/// the person's own configuration names), and would learn which names lie
/// in the directories above the roots, the home itself under a root below
/// it. A saved scan whose root lies above the roots is asked as the tree is.
fn asks(dir: &Path, name: &str) -> bool {
    !crate::live::is_checked() || crate::live::within(dir) || Caches::vendored_marker(name)
}

/// The cache facts of the directory at `path`: the command that regenerates
/// it when a rule confirms it, whether it holds a valid `CACHEDIR.TAG`, and
/// whether a rule's name matched without its marker. `has_marker(dir,
/// name)` says whether `dir` holds a file `name`; the ancestors are asked
/// nearest first ([`Caches::taking`]).
fn cache_facts(
    caches: &Caches,
    path: &Path,
    has_marker: impl Fn(&Path, &str) -> bool,
) -> (Option<&'static str>, bool, bool) {
    let tag = crate::live::cachedir_tag(path);
    let components: Vec<&[u8]> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(name) => Some(name.as_bytes()),
            _ => None,
        })
        .collect();
    // The ancestor with k components is the (len - k)th; the 0th is the
    // path itself.
    let ancestors: Vec<&Path> = path.ancestors().collect();
    let holds = |k: usize, marker: &str| {
        ancestors
            .get(components.len() - k)
            .is_some_and(|dir| has_marker(dir, marker))
    };
    if let Some((rule, _)) = caches.taking(&components, holds, tag) {
        return (Some(rule.regenerable_by.as_str()), tag, false);
    }
    let name = path.file_name().map_or(&[][..], OsStr::as_bytes);
    (None, tag, caches.named(name).next().is_some())
}

/// The evidence line of the cache facts, when there is one.
fn cache_evidence(
    caches: &Caches,
    path: &Path,
    regenerable_by: Option<&str>,
    cachedir_tag: bool,
) -> Option<String> {
    let name = path.file_name().map_or(&[][..], OsStr::as_bytes);
    let shown = String::from_utf8_lossy(name);
    match (regenerable_by, cachedir_tag) {
        (Some(by), true) => Some(format!(
            "caches.toml: {shown}, a valid CACHEDIR.TAG; regenerated by {by}"
        )),
        (Some(by), false) => Some(format!(
            "caches.toml: rule {shown}, its marker in an ancestor; regenerated by {by}"
        )),
        (None, _) if caches.named(name).next().is_some() => Some(format!(
            "caches.toml: {shown} names a cache rule, but no marker is where the rule looks"
        )),
        (None, true) => Some("CACHEDIR.TAG: valid".to_owned()),
        (None, false) => None,
    }
}

/// `confidence` ([module docs](self)): `low` where the git lookup failed or
/// a fact is `unknown` (the index read failed, or the directory was not
/// entered); `medium` below a sparse index's directory entry, or for a
/// `bound` (a bound rather than an exact figure, or a cache name without its
/// marker); else `high`.
fn confidence(git: GitSaid, unknown: bool, bound: bool) -> &'static str {
    match git {
        GitSaid::Failed => "low",
        _ if unknown => "low",
        GitSaid::SparseEntry => "medium",
        GitSaid::Clear if bound => "medium",
        GitSaid::Clear => "high",
    }
}

/// How a git lookup went, as `confidence` reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitSaid {
    /// git's facts as git gives them, or no repository.
    Clear,
    /// The path lies below a sparse index's directory entry: nothing there
    /// reads as tracked, though git may track it.
    SparseEntry,
    /// The lookup failed.
    Failed,
}

/// Git's facts of `path`, and how the lookup went; evidence for each.
fn git_facts(
    path: &Path,
    is_dir: bool,
    q: &ExplainQuery<'_>,
    evidence: &mut Vec<String>,
) -> (Option<ExplainGit>, GitSaid) {
    match git::facts(path, is_dir, q.env) {
        Ok(Some(facts)) => {
            evidence.push(format!(
                "git: the repository at {}",
                facts.repo_root.display()
            ));
            let mut said = GitSaid::Clear;
            if let Some(span) = facts.sparse_entry {
                // The entry named from the path's own components, never from
                // the index's bytes.
                let below = path.strip_prefix(&facts.repo_root).unwrap_or(path);
                let entry: PathBuf = below.components().take(span).collect();
                evidence.push(format!(
                    "git: {} is one entry of a sparse index, which lists none of the files below it",
                    facts.repo_root.join(entry).display()
                ));
                said = GitSaid::SparseEntry;
            }
            (
                Some(ExplainGit {
                    repo_root: facts.repo_root.to_string_lossy().into_owned(),
                    ignored: facts.ignored,
                    precious: facts.precious,
                    tracked_inside: facts.tracked_inside,
                }),
                said,
            )
        }
        Ok(None) => (None, GitSaid::Clear),
        Err(e) => {
            evidence.push(format!("git: the lookup failed: {e}"));
            (None, GitSaid::Failed)
        }
    }
}

#[cfg(test)]
mod tests;
