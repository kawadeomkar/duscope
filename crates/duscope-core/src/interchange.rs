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

use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::OsStringExt;

use crate::CoreError;
use crate::index::reader::range::{Held, Pass};
use crate::index::reader::{Placed, misplaced, name_of};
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
        overlays: Overlays::of(index),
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
             f.btime, f.mode, f.uid, f.gid, f.nlink, f.kind, f.flags, d.depth + 1, f.parent_id, \
             d.dev FROM files AS f LEFT JOIN dirs AS d ON d.id = f.parent_id \
             WHERE f.id BETWEEN ?1 AND ?2 ORDER BY f.id",
        )
        .map_err(corrupt)?;
    let mut dir_rows = dirs.query([base, last]).map_err(corrupt)?;
    let mut file_rows = files.query([base, last]).map_err(corrupt)?;
    // Each row with where it lies, which the pass holds before it is
    // written ([`Pass`]): every id from the exported entry's to its
    // `last_id`, none left out, so that a read a damaged page ends early
    // fails at the first id it did not reach; and at the root, whose rows
    // no hold took first, a directory whose `last_id` takes in a later
    // sibling fails at the sibling.
    let mut next_dir = || -> rusqlite::Result<Option<(Placed, Row)>> {
        let Some(r) = dir_rows.next()? else {
            return Ok(None);
        };
        let placed = Placed {
            id: r.get(0)?,
            parent: r.get(17)?,
            dir: Some((r.get(18)?, r.get(1)?)),
        };
        Ok(Some((placed, facts.dir(r)?)))
    };
    let mut next_file = || -> rusqlite::Result<Option<(Placed, Row)>> {
        let Some(r) = file_rows.next()? else {
            return Ok(None);
        };
        let placed = Placed {
            id: r.get(0)?,
            parent: r.get(15)?,
            dir: None,
        };
        Ok(Some((placed, facts.file(r)?)))
    };
    let pass = Pass::new(
        index,
        base,
        last,
        std::iter::from_fn(|| next_dir().transpose()),
        std::iter::from_fn(|| next_file().transpose()),
    )
    .map_err(corrupt)?;
    for row in pass {
        match row.map_err(corrupt)? {
            Held::Dir(row) | Held::File(row) => each(&row)?,
        }
    }
    sound(index)
}

/// What turns the index's rows into [`Row`] values.
struct Facts<'a> {
    index: &'a Index,
    /// The exported entry, named by its absolute path.
    base: u32,
    base_depth: u32,
    inodes: HashMap<u32, (u64, u64)>,
    unentered: HashMap<u32, &'static str>,
    overlays: Overlays,
}

/// The overlay volumes a scan met, by device: their files' links the
/// scan's accounting leaves out of `hardlinks` and `shared_members` on
/// purpose, since inode numbers are not stable across an overlay's layers
/// ([`crate::accounting::charge`]). A directory's row gives the device of
/// the volume it lies on; a scan of a single file has no directory row, and
/// its file lies on the root's volume.
struct Overlays {
    devs: HashSet<u64>,
    root: Option<u64>,
}

impl Overlays {
    /// The devices of `index`'s volumes whose filesystem type is `overlay`
    /// (the walk's [`duscope_walk::VolumeClass::Overlay`]), and the root's:
    /// the first volume the scan entered.
    fn of(index: &Index) -> Overlays {
        let volumes = index.volumes();
        Overlays {
            devs: volumes
                .iter()
                .filter(|v| v.fs_type.eq_ignore_ascii_case("overlay"))
                .map(|v| v.dev)
                .collect(),
            root: volumes.iter().find(|v| v.entered).map(|v| v.dev),
        }
    }

    /// Whether a file whose parent directory is on `dev` (`None`: the root
    /// of a scan of a single file) lies on an overlay.
    fn contain(&self, dev: Option<u64>) -> bool {
        dev.or(self.root)
            .is_some_and(|dev| self.devs.contains(&dev))
    }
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
        // A file of more than one link, or of a count the scan did not
        // know, is in its inode's group of links, which `shared_members`
        // and `hardlinks` hold ([`inodes`]): where they give it none, their
        // read left its row out. A file on an overlay is in none
        // ([`Overlays`]).
        let nlink = row.get::<_, Option<i64>>(11)?;
        if !self.inodes.contains_key(&id)
            && nlink.is_none_or(|n| n > 1)
            && !self
                .overlays
                .contain(row.get::<_, Option<i64>>(16)?.map(unsigned))
        {
            return Err(misplaced(
                "files",
                id,
                &format!(
                    "it has {} links, but shared_members and hardlinks give it no inode",
                    nlink.map_or_else(|| "an unknown count of".to_owned(), |n| n.to_string())
                ),
            ));
        }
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

/// Each hard-linked file's device and inode between `first` and `last`. A
/// read that a damaged page ends early leaves files out, which the export
/// holds each file of more than one link to ([`Facts::file`]).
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
