//! Interchange: a saved scan written in the formats other tools read:
//! [`ncdu`] JSON (`ncdu -f`), `GrandPerspective`'s [`gpscan`] (gzip XML,
//! format 7), `QDirStat`'s [`qdirstat`] cache file, and [`flat`] NDJSON and
//! CSV, a row an entry, for `jq` and pandas; and the trees other tools
//! wrote, read back ([`import`]).
//!
//! Every format is written from [`walk`]: the entries under one, in
//! pre-order (a directory, its files, then its subdirectories, each
//! bytewise, as the index numbers them), read from the index's two entry
//! tables in id order and merged, so an export holds a row in memory at a
//! time; a format that names each row by its path builds it in one buffer,
//! cut back on the way up, so that the path takes the depth times a name,
//! the depth the rows' last ids nest to (`Paths`). The row's text beside
//! it takes a few times the path: in CSV, for a path that is not UTF-8,
//! about eight (the path as text, three bytes for each byte that is not
//! UTF-8, its base64, and the record).

pub mod flat;
pub mod gpscan;
pub mod import;
pub mod ncdu;
pub mod qdirstat;

use std::collections::HashMap;
use std::os::unix::ffi::OsStringExt;

use rusqlite::OptionalExtension;

use crate::CoreError;
use crate::index::reader::{Nesting, Placed, layout_error, misplaced, missing, name_of};
use crate::index::{AUTOMOUNT, EXCLUDED, EXCLUDED_CACHE, Index, LATER_LINK};
use crate::query::TreeView;

/// What a row's kind is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// A directory.
    Dir,
    /// A regular file.
    File,
    /// A symbolic link.
    Symlink,
    /// Anything else: a socket, a FIFO, a device.
    Other,
}

/// A directory's facts, beside its row's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirFacts {
    /// The last id in its subtree.
    pub last_id: u32,
    /// Its device.
    pub dev: u64,
    /// Apparent bytes under it, hard links once.
    pub cum_apparent: u64,
    /// Bytes on disk under it, hard links and clones once.
    pub cum_allocated: u64,
    /// Whether the scan could not read it.
    pub unreadable: bool,
}

/// An entry as the exports write it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Its pre-order id.
    pub id: u32,
    /// How far below the exported entry it is; the exported entry is 0.
    pub depth: u32,
    /// Its name; the exported entry's absolute path for it.
    pub name: Vec<u8>,
    /// What it is.
    pub kind: RowKind,
    /// Its own apparent bytes.
    pub apparent: u64,
    /// Its own bytes on disk.
    pub allocated: u64,
    /// Whether its bytes are in the totals (false for a later hard link,
    /// a clone member charged elsewhere).
    pub charged: bool,
    /// A later link of a hard-linked file: its bytes count at the first.
    pub later_link: bool,
    /// Its modification time, ns.
    pub mtime_ns: i64,
    /// Its access time, ns, where collected.
    pub atime_ns: Option<i64>,
    /// Its creation time, ns, where collected and kept.
    pub btime_ns: Option<i64>,
    /// `st_mode`, where collected.
    pub mode: Option<u32>,
    /// Its owner, where collected.
    pub uid: Option<u32>,
    /// Its group, where collected.
    pub gid: Option<u32>,
    /// Its link count; `None` where the scan recorded none (an import
    /// whose file lists a hard link without its count).
    pub nlink: Option<u64>,
    /// A hard-linked file's device and inode.
    pub inode: Option<(u64, u64)>,
    /// Why the scan listed it without entering it, as ncdu names it:
    /// `pattern` (an exclude), `otherfs` (another filesystem, an automount
    /// point not mounted included), `kernfs`, or `frmlink` (the volume a
    /// macOS scan reaches through its firmlinks).
    pub excluded: Option<&'static str>,
    /// A directory's facts.
    pub dir: Option<DirFacts>,
}

/// Holds the rows an export of entry `base` reads to the layout, before it
/// writes anything: those of a directory's subtree below the root, as a
/// verb asked about the directory holds them. The root's, the whole scan's,
/// are held one by one as [`walk`] reads them.
///
/// # Errors
///
/// [`CoreError::IndexCorrupt`] when a row breaks the layout, or when a read
/// of the index failed before.
pub fn held(index: &Index, base: u32) -> Result<(), CoreError> {
    index.held_subtree(base)?;
    sound(index)
}

/// The index's failed read, if one failed, as [`CoreError::IndexCorrupt`].
fn sound(index: &Index) -> Result<(), CoreError> {
    match index.failure() {
        Some(message) => Err(CoreError::IndexCorrupt {
            file: index.file().display().to_string(),
            message,
            budget_cut: index.budget_cut(),
        }),
        None => Ok(()),
    }
}

/// Calls `each` with every entry from `base` down, in pre-order, its rows
/// held to the layout first ([`held`]).
///
/// # Errors
///
/// [`CoreError::IndexCorrupt`] when the index cannot be read, and
/// whatever `each` returns.
pub fn walk(
    index: &Index,
    base: u32,
    mut each: impl FnMut(&Row) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    held(index, base)?;
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    let last = index.node(base).last_id;
    let facts = Facts {
        index,
        base,
        base_depth: index.node(base).depth,
        inodes: inodes(index, base, last).map_err(corrupt)?,
        unentered: unentered(index),
    };
    let db = index.db();
    let mut dirs = db
        .prepare(
            "SELECT id, last_id, name, apparent, allocated, cum_apparent, cum_allocated, \
             mtime, atime, btime, mode, uid, gid, flags, errors IS NOT NULL, dev, depth, \
             parent_id, files_end FROM dirs WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
        )
        .map_err(corrupt)?;
    let mut files = db
        .prepare(
            "SELECT f.id, f.name, f.apparent, f.allocated, f.charged, f.mtime, f.atime, \
             f.btime, f.mode, f.uid, f.gid, f.nlink, f.kind, f.flags, d.depth + 1, f.parent_id \
             FROM files AS f LEFT JOIN dirs AS d ON d.id = f.parent_id \
             WHERE f.id BETWEEN ?1 AND ?2 ORDER BY f.id",
        )
        .map_err(corrupt)?;
    let mut dir_rows = dirs.query([base, last]).map_err(corrupt)?;
    let mut file_rows = files.query([base, last]).map_err(corrupt)?;
    // Each row with where it lies, which is held before it is written: at
    // the root, whose rows no hold took first, a directory whose `last_id`
    // takes in a later sibling fails at the sibling.
    let mut next_dir = || -> rusqlite::Result<Option<(Row, Placed)>> {
        let Some(r) = dir_rows.next()? else {
            return Ok(None);
        };
        let placed = Placed {
            id: r.get(0)?,
            parent: r.get(17)?,
            dir: Some((r.get(18)?, r.get(1)?)),
        };
        Ok(Some((facts.dir(r)?, placed)))
    };
    let mut next_file = || -> rusqlite::Result<Option<(Row, Placed)>> {
        let Some(r) = file_rows.next()? else {
            return Ok(None);
        };
        let placed = Placed {
            id: r.get(0)?,
            parent: r.get(15)?,
            dir: None,
        };
        Ok(Some((facts.file(r)?, placed)))
    };
    let mut ids = Ids::new(index, base, last).map_err(corrupt)?;
    let mut dir = next_dir().map_err(corrupt)?;
    let mut file = next_file().map_err(corrupt)?;
    // The two tables share one id sequence: the smaller id comes first.
    loop {
        match (dir.take(), file.take()) {
            (Some((d, at)), f) if f.as_ref().is_none_or(|(f, _)| d.id < f.id) => {
                ids.hold(&at).map_err(corrupt)?;
                each(&d)?;
                dir = next_dir().map_err(corrupt)?;
                file = f;
            }
            (d, Some((f, at))) => {
                ids.hold(&at).map_err(corrupt)?;
                each(&f)?;
                file = next_file().map_err(corrupt)?;
                dir = d;
            }
            _ => break,
        }
    }
    ids.done().map_err(corrupt)?;
    sound(index)
}

/// The ids [`walk`] reads, held to the layout as it reads them: every id
/// from the exported entry's to its `last_id`, each a row of one table,
/// in order and none left out, each row where the rows before it place it
/// ([`Nesting`]); for the root, its `last_id` the last id of the scan, and
/// below it, the row after its `last_id` one that its subtree does not
/// hold.
///
/// A table's rows in a range of ids are read from its key, which says
/// where the range ends: a damaged page whose key reads past `last_id`
/// ends the read there, as the range's end would, without an error, and
/// every row after it is left out. So the walk holds what it read to what
/// the layout says it must read, and a read cut short fails at the first
/// id it did not reach, before the walk returns.
struct Ids<'a> {
    index: &'a Index,
    nesting: Nesting,
    /// The id the next row must have; past `last`, none.
    next: Option<u32>,
    last: u32,
}

impl<'a> Ids<'a> {
    /// The ids of the subtree of `base`, which ends at `last`.
    fn new(index: &'a Index, base: u32, last: u32) -> rusqlite::Result<Ids<'a>> {
        if base == 0 && u64::from(last) + 1 != u64::from(index.len()) {
            return Err(layout_error(format!(
                "the root's last_id {last} is not the scan's last id, one less than n_entries {}",
                index.len()
            )));
        }
        // Below the root, a `last_id` that ends the subtree early would end
        // the walk there just as quietly. The row after an entry's subtree
        // is a later directory of one above the entry, whose parent comes
        // before the entry; one that the entry's subtree places it in is
        // left out by that `last_id`.
        if base != 0 && u64::from(last) + 1 < u64::from(index.len()) {
            let after = last + 1;
            let row: Option<(String, Option<u32>)> = index
                .db()
                .query_row(
                    "SELECT 'dirs', parent_id FROM dirs WHERE id = ?1 \
                     UNION ALL SELECT 'files', parent_id FROM files WHERE id = ?1",
                    [after],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                None => return Err(missing(after, index.len())),
                Some((table, parent)) if parent.is_none_or(|p| p >= base) => {
                    return Err(misplaced(
                        &table,
                        after,
                        &format!(
                            "it follows the last_id {last} of entry {base}, but its parent_id {} \
                             is no directory above that entry",
                            parent.map_or_else(|| "NULL".to_owned(), |p| p.to_string())
                        ),
                    ));
                }
                Some(_) => {}
            }
        }
        Ok(Ids {
            index,
            nesting: Nesting::new(base),
            next: Some(base),
            last,
        })
    }

    /// Holds `row`, the next the walk reads.
    fn hold(&mut self, row: &Placed) -> rusqlite::Result<()> {
        let table = if row.dir.is_some() { "dirs" } else { "files" };
        match self.next {
            Some(next) if row.id > next => return Err(missing(next, self.index.len())),
            Some(next) if row.id == next => {}
            // A second row of an id, or one whose key reads below the
            // id the walk has reached.
            _ => {
                return Err(misplaced(
                    table,
                    row.id,
                    "a walk in id order has read a row of its id or a later one before it",
                ));
            }
        }
        self.nesting.hold(row)?;
        self.next = (row.id < self.last).then(|| row.id + 1);
        Ok(())
    }

    /// Holds that the walk read every id up to `last`.
    fn done(&self) -> rusqlite::Result<()> {
        match self.next {
            Some(next) => Err(missing(next, self.index.len())),
            None => Ok(()),
        }
    }
}

/// What turns the index's rows into [`Row`] values.
struct Facts<'a> {
    index: &'a Index,
    /// The exported entry, named by its absolute path.
    base: u32,
    base_depth: u32,
    inodes: HashMap<u32, (u64, u64)>,
    unentered: HashMap<u32, &'static str>,
}

impl Facts<'_> {
    /// A `dirs` row, in the order `walk` selects its columns.
    fn dir(&self, row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
        let id: u32 = row.get(0)?;
        let flags: u32 = row.get(13)?;
        let depth: u32 = row.get(16)?;
        // A firmlink (`FIRMLINK`) is entered: only the volume behind the
        // firmlinks is left alone, as `unentered` finds. An automount point
        // the scan did not mount has no volume row; it is another
        // filesystem left alone all the same.
        let excluded = if flags & (EXCLUDED | EXCLUDED_CACHE) != 0 {
            Some("pattern")
        } else if flags & AUTOMOUNT != 0 {
            Some("otherfs")
        } else {
            self.unentered.get(&id).copied()
        };
        Ok(Row {
            id,
            depth: depth.saturating_sub(self.base_depth),
            name: self.name("dirs", id, row.get(2)?)?,
            kind: RowKind::Dir,
            apparent: unsigned(row.get(3)?),
            allocated: unsigned(row.get(4)?),
            charged: true,
            later_link: false,
            mtime_ns: row.get(7)?,
            atime_ns: row.get(8)?,
            btime_ns: row.get(9)?,
            mode: row.get(10)?,
            uid: row.get(11)?,
            gid: row.get(12)?,
            nlink: Some(1),
            inode: None,
            excluded,
            dir: Some(DirFacts {
                last_id: row.get(1)?,
                dev: unsigned(row.get(15)?),
                cum_apparent: unsigned(row.get(5)?),
                cum_allocated: unsigned(row.get(6)?),
                unreadable: row.get(14)?,
            }),
        })
    }

    /// A `files` row, in the order `walk` selects its columns.
    fn file(&self, row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
        let id: u32 = row.get(0)?;
        let flags: u32 = row.get(13)?;
        let kind: String = row.get(12)?;
        // One below its parent's, which a file's row is read with. A scan
        // of a single file stores the file as the root, with no directory
        // row: it is read all the same, and is at depth 0. Any other file
        // whose parent is no directory's row breaks the layout.
        let depth = match row.get::<_, Option<u32>>(14)? {
            Some(depth) => depth,
            None if id == 0 => 0,
            None => {
                let parent: Option<u32> = row.get(15)?;
                return Err(misplaced(
                    "files",
                    id,
                    &format!(
                        "its parent_id {} is the id of no directory",
                        parent.map_or_else(|| "NULL".to_owned(), |p| p.to_string())
                    ),
                ));
            }
        };
        Ok(Row {
            id,
            depth: depth.saturating_sub(self.base_depth),
            name: self.name("files", id, row.get(1)?)?,
            kind: match kind.as_str() {
                "file" => RowKind::File,
                "symlink" => RowKind::Symlink,
                _ => RowKind::Other,
            },
            apparent: unsigned(row.get(2)?),
            allocated: unsigned(row.get(3)?),
            charged: row.get(4)?,
            later_link: flags & LATER_LINK != 0,
            mtime_ns: row.get(5)?,
            atime_ns: row.get(6)?,
            btime_ns: row.get(7)?,
            mode: row.get(8)?,
            uid: row.get(9)?,
            gid: row.get(10)?,
            nlink: row.get::<_, Option<i64>>(11)?.map(unsigned),
            inode: self.inodes.get(&id).copied(),
            excluded: None,
            dir: None,
        })
    }

    /// An entry's name, of `table`'s row `id`, refused past
    /// [`crate::index::reader::NAME_BYTES`]; the exported entry's absolute
    /// path for it.
    fn name(&self, table: &str, id: u32, name: Vec<u8>) -> rusqlite::Result<Vec<u8>> {
        let name = name_of(table, id, name)?;
        Ok(if id == self.base {
            crate::query::abs_path(self.index, id)
        } else {
            name
        })
    }
}

/// A size, count or device the index stores as the signed 64-bit integer
/// with the same bits (`docs/index-format.md`): a total past 2^63 - 1 reads
/// back as itself, not as 0.
fn unsigned(n: i64) -> u64 {
    n.cast_unsigned()
}

/// Each hard-linked file's device and inode between `first` and `last`.
fn inodes(index: &Index, first: u32, last: u32) -> rusqlite::Result<HashMap<u32, (u64, u64)>> {
    let mut stmt = index.db().prepare(
        "SELECT s.id, h.dev, h.ino FROM shared_members AS s \
         JOIN hardlinks AS h ON h.first_id = s.link_first \
         WHERE s.id BETWEEN ?1 AND ?2",
    )?;
    let rows = stmt.query_map([first, last], |row| {
        let dev: i64 = row.get(1)?;
        let ino: i64 = row.get(2)?;
        Ok((
            row.get::<_, u32>(0)?,
            (
                u64::from_ne_bytes(dev.to_ne_bytes()),
                u64::from_ne_bytes(ino.to_ne_bytes()),
            ),
        ))
    })?;
    rows.collect()
}

/// The directories the scan did not enter because they are other volumes
/// it left alone, by id, as ncdu names the reason.
fn unentered(index: &Index) -> HashMap<u32, &'static str> {
    let root = index.root_path().to_owned();
    index
        .volumes()
        .into_iter()
        .filter(|v| !v.entered)
        .filter_map(|v| {
            let reason = match v.reason.as_deref() {
                Some("kernel") => "kernfs",
                Some("firmlinked") => "frmlink",
                Some("excluded" | "excluded_cache") => "pattern",
                _ => "otherfs",
            };
            let mount = std::path::PathBuf::from(std::ffi::OsString::from_vec(v.mount_point));
            let rel = mount.strip_prefix(&root).ok()?;
            let parts: Vec<&[u8]> = rel
                .components()
                .map(|c| c.as_os_str().as_encoded_bytes())
                .collect();
            if parts.is_empty() {
                return None;
            }
            index.lookup(parts).map(|id| (id, reason))
        })
        .collect()
}

/// The absolute path of each row, read from the rows in pre-order: one
/// path, grown by a name on the way down and cut back on the way up, as
/// `scans --check` holds the directories above the one it has reached
/// ([`crate::ancestry`]), so that what it holds is the depth times a name,
/// never a path for each directory open. The depth is how deep the rows'
/// last ids nest, whatever their `depth` column says: directories a file
/// calls siblings nest here when each one's last id covers the next.
#[derive(Debug, Default)]
pub(crate) struct Paths {
    /// The path of the row read last.
    path: Vec<u8>,
    /// The directories open, the innermost last: each one's last id and
    /// the length of its path, which begins the path of every row under it.
    open: Vec<(u32, usize)>,
}

impl Paths {
    /// `row`'s absolute path: its parent's, a `/` unless that ends in one,
    /// and its name; a directory's opens for the rows under it.
    pub(crate) fn path(&mut self, row: &Row) -> &[u8] {
        while self.open.last().is_some_and(|&(last, _)| last < row.id) {
            self.open.pop();
        }
        match self.open.last() {
            // The exported entry, named by its absolute path.
            None => {
                self.path.clear();
                self.path.extend_from_slice(&row.name);
            }
            Some(&(_, parent)) => {
                self.path.truncate(parent);
                if self.path.last() != Some(&b'/') {
                    self.path.push(b'/');
                }
                self.path.extend_from_slice(&row.name);
            }
        }
        if let Some(dir) = row.dir {
            self.open.push((dir.last_id, self.path.len()));
        }
        &self.path
    }

    /// The bytes it holds, as allocated: its path's and an entry for each
    /// directory open. A vector never gives back what it allocated as it
    /// shrinks, so this is the most it has held at once.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.path.capacity() + self.open.capacity() * std::mem::size_of::<(u32, usize)>()
    }
}

/// A time in Unix seconds, for the formats that keep whole seconds.
pub(crate) fn seconds(ns: i64) -> i64 {
    ns.div_euclid(1_000_000_000)
}

#[cfg(test)]
mod tests;
