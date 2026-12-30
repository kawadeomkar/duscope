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
//! both tables, merged in id order ([`Pass`]), is how a reader takes them
//! whose rows it plans or writes from; a pass over the directories alone
//! holds every directory's id ([`Ids::dirs_only`]).
//!
//! A read that only adds up a subtree's files is held, more cheaply, by
//! four figures of the ids it read, taken of the rows the statement gives
//! ([`Span`]): how many rows, the least id, the greatest and their sum,
//! with those of the directories in the range, must be each id of the
//! range once. Ids are each table's integer primary key, so in a file
//! whose pages are whole no id comes twice, and a read that leaves an id
//! out, gives one below or above the range, or gives one twice in place of
//! another, fails them. A crafted file whose keys repeat in pairs that
//! balance, one above and one below each id they take the place of, passes
//! them: its sums are then wrong, but of rows inside the range, and no
//! more of them than it has ids; nothing panics, and nothing is read
//! outside the range.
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
        extent(index, base, last)?;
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

/// Holds the extent of the subtree of `base`, which ends at `last`: for the
/// root, its `last_id` the last id of the scan, and below it, the row after
/// its `last_id` one that its subtree does not hold.
///
/// # Errors
///
/// The layout's error when the root's `last_id` is not the scan's last id,
/// or when the row after a subtree below the root lies in it.
fn extent(index: &Index, base: u32, last: u32) -> rusqlite::Result<()> {
    if base == 0 && u64::from(last) + 1 != u64::from(index.len()) {
        return Err(layout_error(format!(
            "the root's last_id {last} is not the scan's last id, one less than n_entries {}",
            index.len()
        )));
    }
    // Below the root, a `last_id` that ends the subtree early would end
    // a read there just as quietly. The row after an entry's subtree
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
    Ok(())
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

/// The figures SQL's aggregates take of the ids a read of a range gives,
/// in the order [`Span::of`] reads them from a row.
pub(crate) const SPAN: &str = "COUNT(*), MIN(id), MAX(id), SUM(id)";

/// The ids a read of a range of ids gave, in four figures: how many rows,
/// the least, the greatest and their sum. The rows of `dirs` and `files`
/// in a subtree's range are each of its ids once when, together, these
/// are those of each id once ([`Span::hold`]): a read that a damaged page
/// ends early gives fewer rows; one that gives a page twice in place of
/// another, more rows or another sum; one whose key reads below the range,
/// a lesser least id. They hold no more than that: a crafted file whose
/// keys repeat in pairs that balance, one above and one below each id they
/// take the place of, gives the right four, and a sum of rows inside the
/// range, no more of them than it has ids, that is not the subtree's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Span {
    rows: i64,
    least: Option<i64>,
    greatest: Option<i64>,
    sum: i128,
}

impl Span {
    /// The figures [`SPAN`] selects, from column `at` of `row` on: a
    /// read's count, least and greatest id, and the ids' sum, which `SQLite`
    /// adds up within 2^63 - 1 or fails (an honest scan's ids, each below
    /// 2^32 and none twice, add up within).
    ///
    /// # Errors
    ///
    /// A column's.
    pub(crate) fn of(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<Span> {
        Ok(Span {
            rows: row.get(at)?,
            least: row.get(at + 1)?,
            greatest: row.get(at + 2)?,
            sum: row.get::<_, Option<i64>>(at + 3)?.map_or(0, i128::from),
        })
    }

    /// The figures of the directories' rows from `first` to `last`, read
    /// by [`SPAN`].
    ///
    /// # Errors
    ///
    /// The read's.
    pub(crate) fn dirs(index: &Index, first: u32, last: u32) -> rusqlite::Result<Span> {
        index.db().query_row(
            &format!("SELECT {SPAN} FROM dirs WHERE id BETWEEN ?1 AND ?2"),
            [first, last],
            |row| Span::of(row, 0),
        )
    }

    /// Adds a row of id `id`, of a read that gives them one at a time.
    pub(crate) fn add(&mut self, id: i64) {
        self.rows = self.rows.saturating_add(1);
        self.least = Some(self.least.map_or(id, |least| least.min(id)));
        self.greatest = Some(self.greatest.map_or(id, |greatest| greatest.max(id)));
        self.sum = self.sum.saturating_add(i128::from(id));
    }

    /// The figures of both reads together.
    #[must_use]
    pub(crate) fn and(self, other: Span) -> Span {
        Span {
            rows: self.rows.saturating_add(other.rows),
            least: self.least.into_iter().chain(other.least).min(),
            greatest: self.greatest.into_iter().chain(other.greatest).max(),
            sum: self.sum.saturating_add(other.sum),
        }
    }

    /// Holds that these are the figures of each id from `first` to `last`
    /// once: `last - first + 1` rows, `first` the least, `last` the
    /// greatest, and their sum `(first + last) * (last - first + 1) / 2`,
    /// in 128 bits.
    ///
    /// # Errors
    ///
    /// The layout's error, naming the range and the figures read.
    pub(crate) fn hold(&self, first: u32, last: u32) -> rusqlite::Result<()> {
        let (low, high) = (i128::from(first), i128::from(last));
        let count = high - low + 1;
        let total = (low + high) * count / 2;
        if i128::from(self.rows) == count
            && self.least == Some(i64::from(first))
            && self.greatest == Some(i64::from(last))
            && self.sum == total
        {
            return Ok(());
        }
        let read = match (self.least, self.greatest) {
            (Some(min), Some(max)) => format!("of ids {min} to {max} that add up to {}", self.sum),
            _ => "of no id".to_owned(),
        };
        Err(layout_error(format!(
            "the rows of dirs and files from id {first} to {last} are not each id once: a read \
             of them gave {} rows {read}, where each id once is {count} rows that add up to \
             {total}",
            self.rows
        )))
    }
}

/// Holds a read of the files of the subtree of `base`, which ends at
/// `last`, by its figures `files`: the subtree's extent as [`Ids::new`]
/// holds it, and, with the figures of its directories, each of its ids
/// once ([`Span::hold`]). The directories' are `dirs` where the caller
/// read them all in a pass that held each ([`Ids::dirs_only`]), else read
/// here ([`Span::dirs`]).
///
/// # Errors
///
/// The layout's error, and a read's.
pub(crate) fn hold_files(
    index: &Index,
    base: u32,
    last: u32,
    files: Span,
    dirs: Option<Span>,
) -> rusqlite::Result<()> {
    extent(index, base, last)?;
    let dirs = match dirs {
        Some(dirs) => dirs,
        None => Span::dirs(index, base, last)?,
    };
    files.and(dirs).hold(base, last)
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
