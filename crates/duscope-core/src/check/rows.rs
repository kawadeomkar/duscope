//! What `scans --check` holds the rows of a saved scan to beyond their
//! layout (`docs/index-format.md`): every directory's stored totals,
//! counts, newest time and depth against the rows of its subtree, the
//! scan's `type_stats` against its files, each file's kind and extension,
//! every name below the root, and the hard-link and clone groups' first
//! ids against their members. A writer that got one of them wrong, or a
//! file edited after its save, fails `index_corrupt`, as a query fails on a
//! row it cannot read.
//!
//! The pass reads `dirs` and `files` side by side in id order, as the
//! layout's does, after it: the layout holds, so each row's parent is the
//! innermost directory whose subtree holds its id. Each open directory
//! adds up its subtree as the rows go by; when its subtree ends, what it
//! added up is held to what it stores, and added to its parent's. What it
//! holds at once is the depth of the tree, and one entry an extension.

use std::collections::BTreeMap;

use crate::index::reader::{layout_error, misplaced, name_fits};
use crate::index::{Index, LATER_LINK};
use crate::rules::ext;

/// The kinds a `files` row may hold: those `docs/index-format.md` lists,
/// and `other`, which the writer stores for any kind it does not name.
pub(crate) const FILE_KINDS: [&str; 8] = [
    "file", "symlink", "other", "socket", "fifo", "char", "block", "unknown",
];

/// What the rows of a directory's subtree add up to, the directory's own
/// included: sizes summed as the roll-up sums them, a sum past 2^64 - 1
/// staying there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sums {
    /// Every row's apparent bytes.
    apparent: u64,
    /// Every row's allocated bytes.
    allocated: u64,
    /// The later links' apparent bytes, which count in no total.
    later_apparent: u64,
    /// The later links' allocated bytes.
    later_allocated: u64,
    /// The allocated bytes of the files charged with none (clone members
    /// the group's first is charged for), which count as `du` counts them.
    uncharged: u64,
    /// The files and other non-directories.
    files: u64,
    /// The directories below it.
    dirs: u64,
    /// The newest modification time.
    newest: i64,
}

impl Sums {
    /// A directory's own row, alone.
    fn dir(apparent: u64, allocated: u64, mtime: i64) -> Sums {
        Sums {
            apparent,
            allocated,
            later_apparent: 0,
            later_allocated: 0,
            uncharged: 0,
            files: 0,
            dirs: 0,
            newest: mtime,
        }
    }

    /// Adds a non-directory's row.
    pub(crate) fn file(&mut self, apparent: u64, allocated: u64, charged: bool, later: bool) {
        self.apparent = self.apparent.saturating_add(apparent);
        self.allocated = self.allocated.saturating_add(allocated);
        if later {
            self.later_apparent = self.later_apparent.saturating_add(apparent);
            self.later_allocated = self.later_allocated.saturating_add(allocated);
        } else if !charged {
            self.uncharged = self.uncharged.saturating_add(allocated);
        }
        self.files = self.files.saturating_add(1);
    }

    /// Adds a subdirectory's subtree.
    fn subtree(&mut self, below: &Sums) {
        self.apparent = self.apparent.saturating_add(below.apparent);
        self.allocated = self.allocated.saturating_add(below.allocated);
        self.later_apparent = self.later_apparent.saturating_add(below.later_apparent);
        self.later_allocated = self.later_allocated.saturating_add(below.later_allocated);
        self.uncharged = self.uncharged.saturating_add(below.uncharged);
        self.files = self.files.saturating_add(below.files);
        self.dirs = self.dirs.saturating_add(below.dirs).saturating_add(1);
        self.newest = self.newest.max(below.newest);
    }

    /// The totals the rows make: `cum_apparent`, `cum_allocated` and
    /// `cum_du_compatible`. The roll-up adds every row (past 2^64 - 1 a
    /// sum stays there), and the charging then takes the later links' bytes
    /// off every total, and the uncharged clone members' bytes on disk off
    /// `cum_allocated` alone, none below 0.
    pub(crate) fn totals(&self) -> [u64; 3] {
        let du = self.allocated.saturating_sub(self.later_allocated);
        [
            self.apparent.saturating_sub(self.later_apparent),
            du.saturating_sub(self.uncharged),
            du,
        ]
    }
}

impl Default for Sums {
    fn default() -> Sums {
        Sums::dir(0, 0, i64::MIN)
    }
}

/// A directory whose subtree the pass is in: its id, last id and depth,
/// what its row stores, and what its subtree's rows have added up to.
struct Open {
    id: u32,
    last: u32,
    depth: i64,
    stored: Stored,
    sums: Sums,
}

/// What a directory's row stores of its subtree.
struct Stored {
    totals: [u64; 3],
    files: u64,
    dirs: u64,
    newest: i64,
}

/// One extension's files, as `type_stats` counts them.
#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    n: u64,
    allocated: u64,
    apparent: u64,
}

/// A size or count, which the index stores as the signed 64-bit value with
/// the same bits.
fn bits(value: i64) -> u64 {
    value.cast_unsigned()
}

/// Holds the rows of `index`, whose layout holds
/// (`super::rows_keep_the_layout`), to what the format promises of them;
/// the first that breaks a promise is the error.
pub(crate) fn rows_keep_their_promises(index: &Index) -> rusqlite::Result<()> {
    let db = index.db();
    let mut dir_rows = db.prepare(
        "SELECT id, depth, name, apparent, allocated, mtime, cum_apparent, cum_allocated, \
         cum_du_compatible, n_files, n_dirs, max_mtime, last_id FROM dirs NOT INDEXED ORDER BY id",
    )?;
    let mut dirs = dir_rows.query([])?;
    let mut file_rows = db.prepare(
        "SELECT id, name, kind, ext, apparent, allocated, charged, mtime, flags \
         FROM files NOT INDEXED ORDER BY id",
    )?;
    let mut files = file_rows.query([])?;
    let mut open: Vec<Open> = Vec::new();
    let mut types: BTreeMap<String, Tally> = BTreeMap::new();
    let mut kept = index.kept("type_stats");
    let (mut dir, mut file) = (dirs.next()?, files.next()?);
    loop {
        let dir_id: Option<u32> = dir.map(|row| row.get(0)).transpose()?;
        let file_id: Option<u32> = file.map(|row| row.get(0)).transpose()?;
        let id = match (dir_id, file_id) {
            (None, None) => break,
            (Some(d), Some(f)) => d.min(f),
            (Some(id), None) | (None, Some(id)) => id,
        };
        while open.last().is_some_and(|o| o.last < id) {
            close(&mut open)?;
        }
        if dir_id == Some(id) {
            let Some(row) = dir else { break };
            let name: Vec<u8> = row.get(2)?;
            is_a_name("dirs", id, &name)?;
            let depth: i64 = row.get(1)?;
            let want = open.last().map_or(0, |o| o.depth.saturating_add(1));
            if depth != want {
                return Err(misplaced(
                    "dirs",
                    id,
                    &format!("its depth {depth} is not one more than its parent's, {want}"),
                ));
            }
            let mtime: i64 = row.get(5)?;
            open.push(Open {
                id,
                last: row.get(12)?,
                depth,
                stored: Stored {
                    totals: [bits(row.get(6)?), bits(row.get(7)?), bits(row.get(8)?)],
                    files: bits(row.get(9)?),
                    dirs: bits(row.get(10)?),
                    newest: row.get(11)?,
                },
                sums: Sums::dir(bits(row.get(3)?), bits(row.get(4)?), mtime),
            });
            dir = dirs.next()?;
        } else {
            let Some(row) = file else { break };
            let name: Vec<u8> = row.get(1)?;
            is_a_name("files", id, &name)?;
            let kind = row.get_ref(2)?.as_str()?;
            if !FILE_KINDS.contains(&kind) {
                return Err(misplaced(
                    "files",
                    id,
                    &format!("its kind {kind:?} is none a row of files holds"),
                ));
            }
            let suffix: String = row.get(3)?;
            // The root's row of a scan of one file holds its whole path.
            if id != 0 && suffix != ext(&name) {
                return Err(misplaced(
                    "files",
                    id,
                    &format!("its ext {suffix:?} is not its name's, {:?}", ext(&name)),
                ));
            }
            let (apparent, allocated) = (bits(row.get(4)?), bits(row.get(5)?));
            let charged: bool = row.get(6)?;
            let mtime: i64 = row.get(7)?;
            let later = row.get::<_, i64>(8)? & i64::from(LATER_LINK) != 0;
            if let Some(dir) = open.last_mut() {
                dir.sums.file(apparent, allocated, charged, later);
                dir.sums.newest = dir.sums.newest.max(mtime);
            }
            if !later {
                if !types.contains_key(&suffix) {
                    kept.row(suffix.len())?;
                }
                let tally = types.entry(suffix).or_default();
                tally.n = tally.n.saturating_add(1);
                tally.apparent = tally.apparent.saturating_add(apparent);
                if charged {
                    tally.allocated = tally.allocated.saturating_add(allocated);
                }
            }
            file = files.next()?;
        }
    }
    while !open.is_empty() {
        close(&mut open)?;
    }
    type_stats(index, types)?;
    groups(index)
}

/// Holds the name of entry `id` in `table`, below the root, to a name a
/// directory lists, as a verb that reads it does ([`name_fits`]), and to
/// one without a NUL, which no listing returns either.
fn is_a_name(table: &str, id: u32, name: &[u8]) -> rusqlite::Result<()> {
    name_fits(table, id, name)?;
    if id != 0 && name.contains(&0) {
        return Err(misplaced(table, id, "its name holds a NUL byte"));
    }
    Ok(())
}

/// Holds directory `id`'s stored totals, `cum_apparent`, `cum_allocated`
/// and `cum_du_compatible`, to what the rows of its subtree make: what a
/// plan that prices the directory from the scan reads (`clean`), held so
/// that a file whose rows match the tree cannot price it at another figure.
/// One pass over the subtree's rows of `dirs` and of `files`; an entry that
/// is not a directory holds no totals.
pub(crate) fn hold_totals(index: &Index, id: u32) -> rusqlite::Result<()> {
    let db = index.db();
    let stored: Option<(u32, [i64; 3])> = db
        .query_row(
            "SELECT last_id, cum_apparent, cum_allocated, cum_du_compatible FROM dirs \
             WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, [row.get(1)?, row.get(2)?, row.get(3)?])),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    let Some((last, stored)) = stored else {
        return Ok(());
    };
    let mut sums = Sums::default();
    let mut dirs = db.prepare("SELECT apparent, allocated FROM dirs WHERE id BETWEEN ?1 AND ?2")?;
    let mut rows = dirs.query([id, last])?;
    while let Some(row) = rows.next()? {
        sums.apparent = sums.apparent.saturating_add(bits(row.get(0)?));
        sums.allocated = sums.allocated.saturating_add(bits(row.get(1)?));
    }
    let mut files = db.prepare(
        "SELECT apparent, allocated, charged, flags FROM files WHERE id BETWEEN ?1 AND ?2",
    )?;
    let mut rows = files.query([id, last])?;
    while let Some(row) = rows.next()? {
        let later = row.get::<_, i64>(3)? & i64::from(LATER_LINK) != 0;
        sums.file(bits(row.get(0)?), bits(row.get(1)?), row.get(2)?, later);
    }
    let names = ["cum_apparent", "cum_allocated", "cum_du_compatible"];
    for ((name, stored), made) in names.iter().zip(stored.map(bits)).zip(sums.totals()) {
        if stored != made {
            return Err(misplaced(
                "dirs",
                id,
                &format!("its {name} {stored} is not what the rows of its subtree make, {made}"),
            ));
        }
    }
    Ok(())
}

/// Holds the innermost open directory to what its subtree's rows add up
/// to, and adds them to its parent's.
fn close(open: &mut Vec<Open>) -> rusqlite::Result<()> {
    let Some(dir) = open.pop() else {
        return Ok(());
    };
    let made = dir.sums.totals();
    let names = ["cum_apparent", "cum_allocated", "cum_du_compatible"];
    for ((name, stored), made) in names.iter().zip(dir.stored.totals).zip(made) {
        if stored != made {
            return Err(misplaced(
                "dirs",
                dir.id,
                &format!("its {name} {stored} is not what the rows of its subtree make, {made}"),
            ));
        }
    }
    for (name, stored, made) in [
        ("n_files", dir.stored.files, dir.sums.files),
        ("n_dirs", dir.stored.dirs, dir.sums.dirs),
    ] {
        if stored != made {
            return Err(misplaced(
                "dirs",
                dir.id,
                &format!("its {name} {stored} is not its subtree's, {made}"),
            ));
        }
    }
    if dir.stored.newest != dir.sums.newest {
        return Err(misplaced(
            "dirs",
            dir.id,
            &format!(
                "its max_mtime {} is not its subtree's newest, {}",
                dir.stored.newest, dir.sums.newest
            ),
        ));
    }
    if let Some(parent) = open.last_mut() {
        parent.sums.subtree(&dir.sums);
    }
    Ok(())
}

/// Holds `type_stats` to `types`, the files' tallies by extension.
fn type_stats(index: &Index, mut types: BTreeMap<String, Tally>) -> rusqlite::Result<()> {
    let mut stmt = index
        .db()
        .prepare("SELECT ext, n, allocated, apparent FROM type_stats")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let suffix: String = row.get(0)?;
        let stored = Tally {
            n: bits(row.get(1)?),
            allocated: bits(row.get(2)?),
            apparent: bits(row.get(3)?),
        };
        let made = types.remove(&suffix).unwrap_or_default();
        if stored != made {
            return Err(layout_error(format!(
                "type_stats: its row for {suffix:?} holds {} files, {} bytes allocated and {} \
                 apparent, where its files make {}, {} and {}",
                stored.n, stored.allocated, stored.apparent, made.n, made.allocated, made.apparent
            )));
        }
    }
    if let Some((suffix, made)) = types.into_iter().next() {
        return Err(layout_error(format!(
            "type_stats: it has no row for {suffix:?}, which {} files have",
            made.n
        )));
    }
    Ok(())
}

/// Holds each hard-link group's and clone group's first id to its lowest
/// member in `shared_members`, and a link group's `seen` to its members.
fn groups(index: &Index) -> rusqlite::Result<()> {
    /// A group that breaks its promise: its `first_id` and `seen` (`NULL`
    /// for a clone group), and its members' lowest id and count.
    type Wrong = (i64, Option<i64>, Option<i64>, Option<i64>);
    for (table, column, seen) in [
        ("hardlinks", "link_first", "seen"),
        ("clones", "clone_first", "NULL"),
    ] {
        let wrong: Option<Wrong> = index
            .db()
            .query_row(
                &format!(
                    "SELECT g.first_id, g.n, m.lowest, m.n FROM \
                     (SELECT first_id, {seen} AS n FROM {table}) AS g \
                     LEFT JOIN (SELECT {column} AS first, min(id) AS lowest, count(*) AS n \
                       FROM shared_members WHERE {column} IS NOT NULL GROUP BY 1) AS m \
                     ON m.first = g.first_id \
                     WHERE m.lowest IS NOT g.first_id OR (g.n IS NOT NULL AND g.n IS NOT m.n) \
                     LIMIT 1"
                ),
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })?;
        if let Some((first, seen, lowest, members)) = wrong {
            let lowest = lowest.map_or_else(|| "none".to_owned(), |l| l.to_string());
            let members = members.unwrap_or(0);
            let what = match seen {
                Some(seen) => format!(", {seen} links seen and {members} members"),
                None => String::new(),
            };
            return Err(layout_error(format!(
                "{table}: the group whose first_id is {first} has its lowest member at {lowest}{what}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
