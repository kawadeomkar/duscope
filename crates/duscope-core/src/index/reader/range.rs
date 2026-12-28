//! Range reads over a saved scan, held to the layout as they read.
//!
//! A table's rows in a range of ids are read from its key, which says where
//! the range ends: a damaged page whose key reads past the range's end ends
//! the read there, as the range's end would, without an error, and every row
//! after it is left out. The file keeps no checksum of a page, so nothing
//! else tells. A verb that counts, sums or lists a subtree's rows by their
//! ids would then answer from part of them. So such a read is held to what
//! the layout says it must read ([`Ids`]): every id from the entry's to its
//! `last_id`, each a row of one table, in order and none left out, each row
//! where the rows before it place it ([`Nesting`]); a read cut short fails
//! at the first id it did not reach, before the verb answers. A pass over
//! both tables, merged in id order ([`Pass`]), is how a reader takes them;
//! a pass over the directories alone holds every directory's id
//! ([`Ids::dirs_only`]).
//!
//! A table whose ids leave gaps (`shared_members`, `hardlinks`) has no such
//! count: it is read whole, which no key ends, and each key it gives must
//! lie above the one before ([`Ascending`]), so that a page read twice, in
//! place of one never read, fails too.

use super::{Nesting, Placed, layout_error, misplaced, missing};
use crate::index::Index;
use crate::query::TreeView;

use rusqlite::OptionalExtension;

/// The ids a pass over a subtree's rows reads, held to the layout as it
/// reads them: every id from the subtree's entry's to its `last_id`, each a
/// row of one table, in order and none left out, each row where the rows
/// before it place it ([`Nesting`]); for the root, its `last_id` the last id
/// of the scan, and below it, the row after its `last_id` one that its
/// subtree does not hold. A pass over the directories alone holds each
/// directory's id where the one before puts it: its first subdirectory's
/// right after its own files, and the next one right after a subtree.
pub(crate) struct Ids<'a> {
    index: &'a Index,
    nesting: Nesting,
    /// The id the next row must have; past `last`, none.
    next: Option<u32>,
    last: u32,
    /// Whether the pass reads the directories alone.
    dirs_only: bool,
    /// The last directory held, when the pass reads the directories
    /// alone: the next must come after its files.
    owner: Option<u32>,
}

impl<'a> Ids<'a> {
    /// The ids of the subtree of `base`, which ends at `last`, in both
    /// tables.
    ///
    /// # Errors
    ///
    /// The layout's error when the root's `last_id` is not the scan's last
    /// id, or when the row after a subtree below the root lies in it.
    pub(crate) fn new(index: &'a Index, base: u32, last: u32) -> rusqlite::Result<Ids<'a>> {
        Self::reading(index, base, last, Nesting::new(base), false)
    }

    /// The directories' ids of the subtree of directory `base`, which ends
    /// at `last`: after a directory, the next row is its first
    /// subdirectory's, right after its own files, or the row right after
    /// its subtree; in a subtree laid out files first, that row is always a
    /// directory's, or past the subtree's end.
    ///
    /// # Errors
    ///
    /// As [`Ids::new`].
    pub(crate) fn dirs_only(index: &'a Index, base: u32, last: u32) -> rusqlite::Result<Ids<'a>> {
        Self::reading(index, base, last, Nesting::dirs_only(base), true)
    }

    fn reading(
        index: &'a Index,
        base: u32,
        last: u32,
        nesting: Nesting,
        dirs_only: bool,
    ) -> rusqlite::Result<Ids<'a>> {
        if base == 0 && u64::from(last) + 1 != u64::from(index.len()) {
            return Err(layout_error(format!(
                "the root's last_id {last} is not the scan's last id, one less than n_entries {}",
                index.len()
            )));
        }
        // Below the root, a `last_id` that ends the subtree early would end
        // the pass there just as quietly. The row after an entry's subtree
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
            nesting,
            next: Some(base),
            last,
            dirs_only,
            owner: None,
        })
    }

    /// Holds `row`, the next the pass reads.
    ///
    /// # Errors
    ///
    /// The layout's error when an id before it was not read, when it comes
    /// again or out of order, or when it does not lie where the rows before
    /// it place it.
    pub(crate) fn hold(&mut self, row: &Placed) -> rusqlite::Result<()> {
        let table = if row.dir.is_some() { "dirs" } else { "files" };
        match self.next {
            Some(next) if row.id > next => return Err(missing(next, self.index.len())),
            Some(next) if row.id == next => {}
            // Read alone, the directories after one come after its files:
            // a directory between is one of the ids its files_end takes in.
            _ => {
                if let Some(owner) = self.owner.filter(|&owner| owner < row.id) {
                    return Err(misplaced(
                        "dirs",
                        owner,
                        &format!(
                            "its files_end takes in id {} as a file, which is not a file whose \
                             parent_id is {owner}",
                            row.id
                        ),
                    ));
                }
                // A second row of an id, or one whose key reads below the
                // id the pass has reached.
                return Err(misplaced(
                    table,
                    row.id,
                    "a pass in id order has read a row of its id or a later one before it",
                ));
            }
        }
        self.nesting.hold(row)?;
        if self.dirs_only {
            self.owner = Some(row.id);
        }
        let after = match (self.dirs_only, row.dir) {
            (true, Some((files_end, last))) if files_end < last => u64::from(files_end) + 1,
            (true, Some((_, last))) => u64::from(last) + 1,
            _ => u64::from(row.id) + 1,
        };
        self.next = u32::try_from(after)
            .ok()
            .filter(|&after| after <= self.last);
        Ok(())
    }

    /// Holds that the pass read every id up to `last`.
    ///
    /// # Errors
    ///
    /// The layout's error naming the first id it did not read.
    pub(crate) fn done(&self) -> rusqlite::Result<()> {
        match self.next {
            Some(next) => Err(missing(next, self.index.len())),
            None => Ok(()),
        }
    }
}

/// A row a [`Pass`] reads: a directory's or a file's.
pub(crate) enum Held<D, F> {
    Dir(D),
    File(F),
}

/// The row a [`Pass`] holds back of one table: none read yet, the next in
/// id order, or none left.
enum Slot<T> {
    Unread,
    Row(Placed, T),
    End,
}

/// One pass over the rows of a subtree in both tables, merged in id order
/// (the two tables share one id sequence: the smaller id comes first), each
/// held by [`Ids`] before it is given. `dirs` and `files` give each table's
/// rows in id order, as `… WHERE id BETWEEN ?1 AND ?2 ORDER BY id` reads
/// them, each with where it lies. A table's next row is read only once the
/// row before it has been given, so a caller that writes each row it gets
/// has written every row before the one whose read fails. Once both tables
/// are read to their end, the pass holds that it read every id
/// ([`Ids::done`]).
pub(crate) struct Pass<'a, D, F, DI, FI> {
    ids: Ids<'a>,
    dirs: DI,
    files: FI,
    dir: Slot<D>,
    file: Slot<F>,
    finished: bool,
}

impl<'a, D, F, DI, FI> Pass<'a, D, F, DI, FI>
where
    DI: Iterator<Item = rusqlite::Result<(Placed, D)>>,
    FI: Iterator<Item = rusqlite::Result<(Placed, F)>>,
{
    /// The pass over the subtree of `base`, which ends at `last`.
    ///
    /// # Errors
    ///
    /// As [`Ids::new`].
    pub(crate) fn new(
        index: &'a Index,
        base: u32,
        last: u32,
        dirs: DI,
        files: FI,
    ) -> rusqlite::Result<Self> {
        Ok(Pass {
            ids: Ids::new(index, base, last)?,
            dirs,
            files,
            dir: Slot::Unread,
            file: Slot::Unread,
            finished: false,
        })
    }

    fn step(&mut self) -> rusqlite::Result<Option<Held<D, F>>> {
        fill(&mut self.dir, &mut self.dirs)?;
        fill(&mut self.file, &mut self.files)?;
        let dir_first = match (&self.dir, &self.file) {
            (Slot::Row(dir, _), Slot::Row(file, _)) => dir.id < file.id,
            (Slot::Row(..), _) => true,
            (_, Slot::Row(..)) => false,
            _ => {
                self.ids.done()?;
                return Ok(None);
            }
        };
        if dir_first {
            let Slot::Row(at, row) = std::mem::replace(&mut self.dir, Slot::Unread) else {
                return Ok(None);
            };
            self.ids.hold(&at)?;
            Ok(Some(Held::Dir(row)))
        } else {
            let Slot::Row(at, row) = std::mem::replace(&mut self.file, Slot::Unread) else {
                return Ok(None);
            };
            self.ids.hold(&at)?;
            Ok(Some(Held::File(row)))
        }
    }
}

/// Reads `slot`'s next row from `rows` where none is held back.
fn fill<T>(
    slot: &mut Slot<T>,
    rows: &mut impl Iterator<Item = rusqlite::Result<(Placed, T)>>,
) -> rusqlite::Result<()> {
    if matches!(slot, Slot::Unread) {
        *slot = match rows.next().transpose()? {
            Some((at, row)) => Slot::Row(at, row),
            None => Slot::End,
        };
    }
    Ok(())
}

impl<D, F, DI, FI> Iterator for Pass<'_, D, F, DI, FI>
where
    DI: Iterator<Item = rusqlite::Result<(Placed, D)>>,
    FI: Iterator<Item = rusqlite::Result<(Placed, F)>>,
{
    type Item = rusqlite::Result<Held<D, F>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let step = self.step();
        self.finished = !matches!(step, Ok(Some(_)));
        step.transpose()
    }
}

/// A read of a subtree's directories that a [`Pass`] holds and that needs
/// nothing else of them: each row's place, as [`dir_at`] reads it.
pub(crate) const DIRS: &str = "SELECT id, parent_id, files_end, last_id FROM dirs \
     WHERE id BETWEEN ?1 AND ?2 ORDER BY id";

/// Where a `dirs` row lies, from its first four columns: `id, parent_id,
/// files_end, last_id`.
pub(crate) fn dir_at(row: &rusqlite::Row<'_>) -> rusqlite::Result<Placed> {
    Ok(Placed {
        id: row.get(0)?,
        parent: row.get(1)?,
        dir: Some((row.get(2)?, row.get(3)?)),
    })
}

/// Where a `files` row lies, from its first two columns: `id, parent_id`.
pub(crate) fn file_at(row: &rusqlite::Row<'_>) -> rusqlite::Result<Placed> {
    Ok(Placed {
        id: row.get(0)?,
        parent: row.get(1)?,
        dir: None,
    })
}

/// Gives `each` every file of the subtree of `base`, which ends at `last`,
/// in id order as `files` reads them, in one [`Pass`] with the subtree's
/// directories ([`DIRS`]): every id of the subtree held, so that a read a
/// damaged page ends early fails. `files` selects the rows `… WHERE id
/// BETWEEN ?1 AND ?2 ORDER BY id`, `id` and `parent_id` first, with
/// `params` (the two ids first). `each` is given each row as it is read,
/// before the pass holds it: for a caller that adds up what it is given,
/// which throws the sums away when the pass fails.
///
/// # Errors
///
/// A read's error, `each`'s, and the layout's ([`Ids`]).
pub(crate) fn each_file(
    index: &Index,
    base: u32,
    last: u32,
    files: &str,
    params: impl rusqlite::Params,
    mut each: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<()>,
) -> rusqlite::Result<()> {
    let db = index.db();
    let mut dirs = db.prepare(DIRS)?;
    let mut files = db.prepare(files)?;
    let dirs = dirs.query_map([base, last], |row| Ok((dir_at(row)?, ())))?;
    let files = files.query_map(params, |row| Ok((file_at(row)?, each(row)?)))?;
    for row in Pass::new(index, base, last, dirs, files)? {
        row?;
    }
    Ok(())
}

/// `a + b`, failing past the range of a 64-bit integer as an SQL sum
/// does.
///
/// # Errors
///
/// `SQLite`'s error for a sum that overflows.
pub(crate) fn sum(a: i64, b: i64) -> rusqlite::Result<i64> {
    a.checked_add(b).ok_or_else(|| {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some("integer overflow".to_owned()),
        )
    })
}

/// The keys of a whole read of a table in its key's order, each above the
/// one before: a table whose ids leave gaps has no count of its rows to
/// hold a range read to, and is read whole instead, which no key ends; a
/// page whose keys read too high, or that the table's interior points to
/// twice in place of another, then gives a key that is not.
pub(crate) struct Ascending<K> {
    table: &'static str,
    last: Option<K>,
}

impl<K: Ord + Copy + std::fmt::Debug> Ascending<K> {
    /// The keys of a whole read of `table`.
    pub(crate) fn new(table: &'static str) -> Ascending<K> {
        Ascending { table, last: None }
    }

    /// Holds `key`, the next the read gives.
    ///
    /// # Errors
    ///
    /// The layout's error when `key` is not above the one before.
    pub(crate) fn hold(&mut self, key: K) -> rusqlite::Result<()> {
        if let Some(last) = self.last
            && key <= last
        {
            return Err(layout_error(format!(
                "{}: a read of the whole table in key order gave the key {key:?} after {last:?}",
                self.table
            )));
        }
        self.last = Some(key);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
