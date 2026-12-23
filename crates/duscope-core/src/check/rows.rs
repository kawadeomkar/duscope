//! What `scans --check` holds the rows of a saved scan to beyond their
//! layout (`docs/index-format.md`): every directory's stored totals,
//! counts, newest time and depth against the rows of its subtree, the
//! scan's `type_stats` against its files, each file's kind and extension,
//! every name below the root, the hard-link and clone groups' first ids
//! against their members, each uncharged file against its group, and each
//! row of `scan_errors` against a directory. A writer that got one of them wrong, or a
//! file edited after its save, fails `index_corrupt`, as a query fails on a
//! row it cannot read.
//!
//! The pass reads `dirs` and `files` side by side in id order, as the
//! layout's does, after it: the layout holds, so each row's parent is the
//! innermost directory whose subtree holds its id. Each open directory
//! adds up its subtree as the rows go by; when its subtree ends, what it
//! added up is held to what it stores, and added to its parent's. What it
//! holds at once is the depth of the tree, and one entry an extension.
//!
//! A directory the excludes kept the scan out of (flag bit 10 or 11)
//! counts nothing in the totals of a file of `index_version` 2.2 or later,
//! which records it: a pass holds such a file to that from its first row.
//! A 2.0 or 2.1 file, with the same keys and flags, does not say which it
//! holds: v0.4.0 and the releases before it counted the directory's own
//! size, and builds before 2.2 may have counted nothing. A pass holds such
//! a file to one of the two throughout, and the first excluded directory
//! whose two readings differ settles which, by what it stores
//! ([`Excluded`]).

use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, OptionalExtension, Statement};

use crate::index::reader::{error_dir, error_name, layout_error, misplaced, name_fits};
use crate::index::writer::{EXCLUDED, EXCLUDED_CACHE};
use crate::index::{Index, LATER_LINK};
use crate::rules::ext;

/// The kinds a `files` row holds: every release's writer stores `file`,
/// `symlink`, and `other` for any other kind (a socket, a pipe, a device),
/// as `docs/index-format.md` lists them.
pub(crate) const FILE_KINDS: [&str; 3] = ["file", "symlink", "other"];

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

/// A directory whose subtree the pass is in: its id, last id and depth,
/// what its row stores, and what its subtree's rows have added up to.
struct Open {
    id: u32,
    last: u32,
    depth: i64,
    stored: Stored,
    sums: Sums,
    /// For a directory the excludes kept the scan out of, its own apparent
    /// and allocated bytes, which `sums` leaves out and which the file
    /// counts or not ([`Excluded`]).
    excluded: Option<(u64, u64)>,
}

/// How the directories the excludes kept a scan out of count in the
/// totals of the rows a pass reads: nothing, where the file's
/// `index_version` records it; otherwise settled by the first whose subtree
/// makes two different totals with its own size and without it, from what
/// it stores, and held for the rest. Each settled variant names that
/// directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Excluded {
    /// Each counts nothing, as the file's `index_version`, 2.2 or later,
    /// records ([`Index::excluded_count_nothing`]).
    Recorded,
    /// No excluded directory has settled it yet.
    Unsettled,
    /// Each counts nothing, as a 2.1 file a build before 2.2 wrote may
    /// count it.
    Nothing(u32),
    /// Each counts its own size, as a file v0.4.0 or an earlier release
    /// wrote counts it.
    OwnSize(u32),
}

/// Why an excluded directory's stored totals are held to the figures they
/// are, for the message when one is not.
enum Rule {
    /// The file's `index_version` records that each counts nothing.
    Recorded,
    /// The rule an earlier excluded directory settled: what one counts,
    /// and that directory's id.
    Settled(&'static str, u32),
    /// Unsettled, the totals that counting its own size would make, which
    /// its stored totals are not either.
    Neither([u64; 3]),
}

impl Excluded {
    /// What excluded directory `id`, which stores `stored`, adds up to:
    /// `bare`, its subtree's rows without its own `size`, or the same with
    /// it, as the rule counts it, which it settles if it is the first whose
    /// two differ. With why, when the rule decided it.
    fn counted(
        &mut self,
        id: u32,
        stored: [u64; 3],
        bare: Sums,
        (apparent, allocated): (u64, u64),
    ) -> (Sums, Option<Rule>) {
        let mut own = bare;
        own.apparent = own.apparent.saturating_add(apparent);
        own.allocated = own.allocated.saturating_add(allocated);
        match *self {
            Excluded::Recorded => (bare, Some(Rule::Recorded)),
            Excluded::Nothing(by) => (bare, Some(Rule::Settled("nothing", by))),
            Excluded::OwnSize(by) => (own, Some(Rule::Settled("its own size", by))),
            Excluded::Unsettled if bare.totals() == own.totals() => (bare, None),
            Excluded::Unsettled if stored == own.totals() => {
                *self = Excluded::OwnSize(id);
                (own, None)
            }
            Excluded::Unsettled if stored == bare.totals() => {
                *self = Excluded::Nothing(id);
                (bare, None)
            }
            Excluded::Unsettled => (bare, Some(Rule::Neither(own.totals()))),
        }
    }
}

/// What a pass holds the rows it reads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// Every promise of every row (`scans --check`).
    All,
    /// The totals of the first directory, and of each excluded directory
    /// in its subtree, which say how the first counts them (`clean`).
    Totals,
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

/// The size in column `at` of entry `id`'s row of `table`, its `what`. A
/// negative one is refused: no writer stores one (a scan's sizes come from
/// `stat`'s signed fields, up to 2^63 - 1, and an import caps its sizes
/// there), and its bits, read as an unsigned size, would add up past 2^64
/// - 1 where its signed value takes bytes off a sum.
fn size(
    row: &rusqlite::Row<'_>,
    at: usize,
    table: &str,
    id: u32,
    what: &str,
) -> rusqlite::Result<u64> {
    let value: i64 = row.get(at)?;
    if value < 0 {
        return Err(misplaced(
            table,
            id,
            &format!("its {what} {value} is negative"),
        ));
    }
    Ok(bits(value))
}

/// Why a later link (flag bit 12) that no hard-link group places after its
/// first link is refused.
const NOT_A_LATER_LINK: &str =
    "it is a later link (flag bit 12) of no hard-link group whose first link comes before it";

/// Why a file charged none of its bytes, not a later link, that no clone
/// group places after its first member is refused.
const NOT_A_LATER_CLONE: &str = "it is charged none of its bytes, and is neither a later link nor \
                                 a clone of a group whose first member comes before it";

/// The groups the uncharged files a pass reads belong to. Every writer
/// leaves a file's bytes out of the totals above it (`charged` 0) only for
/// a later link of a hard-link group or a later member of a clone group
/// (`shared_members`, whose `link_first` or `clone_first` is the group's
/// first member, a lower id); a file that is neither would hide its bytes
/// from every total, the rows and the totals still agreeing.
struct Members<'a> {
    /// A file's row of `shared_members`.
    stmt: Statement<'a>,
    /// The first ids of the hard-link groups the later links name, and of
    /// the clone groups the other uncharged files name, each with the
    /// first file that names it: held to a group of `hardlinks` or
    /// `clones` once the pass is over.
    links: HashMap<i64, u32>,
    clones: HashMap<i64, u32>,
}

impl<'a> Members<'a> {
    fn new(db: &'a Connection) -> rusqlite::Result<Members<'a>> {
        Ok(Members {
            stmt: db.prepare("SELECT link_first, clone_first FROM shared_members WHERE id = ?1")?,
            links: HashMap::new(),
            clones: HashMap::new(),
        })
    }

    /// Holds file `id`, a later link (`later`) or charged none of its
    /// bytes, to a member of a group whose first member comes before it.
    fn hold(&mut self, id: u32, later: bool) -> rusqlite::Result<()> {
        let (link, clone): (Option<i64>, Option<i64>) = self
            .stmt
            .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?
            .unwrap_or_default();
        let (first, firsts, why) = if later {
            (link, &mut self.links, NOT_A_LATER_LINK)
        } else {
            (clone, &mut self.clones, NOT_A_LATER_CLONE)
        };
        match first.filter(|&first| first < i64::from(id)) {
            Some(first) => {
                firsts.entry(first).or_insert(id);
                Ok(())
            }
            None => Err(misplaced("files", id, why)),
        }
    }

    /// Holds each group the files named to a group of its table: one
    /// read of `hardlinks`, and of `clones`, when a file named one.
    fn exist(self, db: &Connection) -> rusqlite::Result<()> {
        for (table, mut firsts, why) in [
            ("hardlinks", self.links, NOT_A_LATER_LINK),
            ("clones", self.clones, NOT_A_LATER_CLONE),
        ] {
            if firsts.is_empty() {
                continue;
            }
            let mut stmt = db.prepare(&format!("SELECT first_id FROM {table}"))?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                firsts.remove(&row.get::<_, i64>(0)?);
                if firsts.is_empty() {
                    break;
                }
            }
            if let Some(&id) = firsts.values().min() {
                return Err(misplaced("files", id, why));
            }
        }
        Ok(())
    }
}

/// Holds the rows of `index`, whose layout holds
/// (`super::rows_keep_the_layout`), to what the format promises of them;
/// the first that breaks a promise is the error.
pub(crate) fn rows_keep_their_promises(index: &Index) -> rusqlite::Result<()> {
    // The groups first, so that one whose first_id is not its lowest
    // member's is named as such, not by a member it no longer holds.
    groups(index)?;
    let types = pass(index, (0, u32::MAX), Hold::All)?;
    type_stats(index, types)?;
    scan_errors(index)
}

/// One pass over the rows of `dirs` and `files` whose ids lie in `range`,
/// in id order, holding them as `hold` says: with [`Hold::All`], the
/// files' tallies by extension, for `type_stats`.
#[allow(clippy::too_many_lines)] // a directory's row, then a file's
fn pass(
    index: &Index,
    (first, last): (u32, u32),
    hold: Hold,
) -> rusqlite::Result<BTreeMap<String, Tally>> {
    let db = index.db();
    let mut dir_rows = db.prepare(
        "SELECT id, depth, name, apparent, allocated, mtime, cum_apparent, cum_allocated, \
         cum_du_compatible, n_files, n_dirs, max_mtime, last_id, flags FROM dirs NOT INDEXED \
         WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
    )?;
    let mut dirs = dir_rows.query([first, last])?;
    let mut file_rows = db.prepare(
        "SELECT id, name, kind, ext, apparent, allocated, charged, mtime, flags \
         FROM files NOT INDEXED WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
    )?;
    let mut files = file_rows.query([first, last])?;
    let mut open: Vec<Open> = Vec::new();
    let mut members = Members::new(db)?;
    let mut excluded = if index.excluded_count_nothing() {
        Excluded::Recorded
    } else {
        Excluded::Unsettled
    };
    let mut types: BTreeMap<String, Tally> = BTreeMap::new();
    let mut kept = index.kept("type_stats");
    let all = hold == Hold::All;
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
            close(&mut open, &mut excluded, hold)?;
        }
        if dir_id == Some(id) {
            let Some(row) = dir else { break };
            let mut depth = 0;
            if all {
                let name: Vec<u8> = row.get(2)?;
                is_a_name("dirs", id, &name)?;
                depth = row.get(1)?;
                let want = open.last().map_or(0, |o| o.depth.saturating_add(1));
                if depth != want {
                    return Err(misplaced(
                        "dirs",
                        id,
                        &format!("its depth {depth} is not one more than its parent's, {want}"),
                    ));
                }
            }
            let apparent = size(row, 3, "dirs", id, "apparent")?;
            let allocated = size(row, 4, "dirs", id, "allocated")?;
            let mtime: i64 = row.get(5)?;
            let left_out = row.get::<_, i64>(13)? & i64::from(EXCLUDED | EXCLUDED_CACHE) != 0;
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
                sums: if left_out {
                    Sums::dir(0, 0, mtime)
                } else {
                    Sums::dir(apparent, allocated, mtime)
                },
                excluded: left_out.then_some((apparent, allocated)),
            });
            dir = dirs.next()?;
        } else {
            let Some(row) = file else { break };
            let mut suffix = None;
            if all {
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
                let text: String = row.get(3)?;
                // The root's row of a scan of one file holds its whole path.
                if id != 0 && text != ext(&name) {
                    return Err(misplaced(
                        "files",
                        id,
                        &format!("its ext {text:?} is not its name's, {:?}", ext(&name)),
                    ));
                }
                suffix = Some(text);
            }
            let apparent = size(row, 4, "files", id, "apparent")?;
            let allocated = size(row, 5, "files", id, "allocated")?;
            let charged: bool = row.get(6)?;
            let mtime: i64 = row.get(7)?;
            let later = row.get::<_, i64>(8)? & i64::from(LATER_LINK) != 0;
            if later || !charged {
                members.hold(id, later)?;
            }
            if let Some(dir) = open.last_mut() {
                dir.sums.file(apparent, allocated, charged, later);
                dir.sums.newest = dir.sums.newest.max(mtime);
            }
            if let Some(suffix) = suffix.filter(|_| !later) {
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
        close(&mut open, &mut excluded, hold)?;
    }
    members.exist(db)?;
    Ok(types)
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
/// So are the stored totals of each excluded directory in the subtree,
/// whose own blocks the plan adds back where its total leaves them out
/// (`excluded_bytes`): the subtree counts them one way throughout
/// ([`Excluded`]). One pass over the subtree's rows of `dirs` and of
/// `files`; an entry that is not a directory holds no totals.
pub(crate) fn hold_totals(index: &Index, id: u32) -> rusqlite::Result<()> {
    let last: Option<u32> = index
        .db()
        .query_row("SELECT last_id FROM dirs WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    match last {
        Some(last) => pass(index, (id, last), Hold::Totals).map(drop),
        None => Ok(()),
    }
}

/// Holds the innermost open directory to what its subtree's rows add up
/// to, as `hold` says, and adds them to its parent's; an excluded one, as
/// the rows read so far count one (`excluded`).
fn close(open: &mut Vec<Open>, excluded: &mut Excluded, hold: Hold) -> rusqlite::Result<()> {
    let Some(dir) = open.pop() else {
        return Ok(());
    };
    let (sums, rule) = match dir.excluded {
        Some(own) => excluded.counted(dir.id, dir.stored.totals, dir.sums, own),
        None => (dir.sums, None),
    };
    if hold == Hold::All || open.is_empty() || dir.excluded.is_some() {
        let names = ["cum_apparent", "cum_allocated", "cum_du_compatible"];
        for (i, (name, (stored, made))) in names
            .iter()
            .zip(dir.stored.totals.into_iter().zip(sums.totals()))
            .enumerate()
        {
            if stored == made {
                continue;
            }
            let why = match &rule {
                None => String::new(),
                Some(Rule::Recorded) => ": an excluded directory counts nothing in a file of \
                                         index_version 2.2 or later"
                    .to_owned(),
                Some(Rule::Settled(counts, by)) => format!(
                    ": an excluded directory counts {counts} in this file, as dirs row {by} does"
                ),
                Some(Rule::Neither(own)) => format!(", or {} with its own size", own[i]),
            };
            return Err(misplaced(
                "dirs",
                dir.id,
                &format!(
                    "its {name} {stored} is not what the rows of its subtree make, {made}{why}"
                ),
            ));
        }
    }
    if hold == Hold::Totals {
        if let Some(parent) = open.last_mut() {
            parent.sums.subtree(&sums);
        }
        return Ok(());
    }
    for (name, stored, made) in [
        ("n_files", dir.stored.files, sums.files),
        ("n_dirs", dir.stored.dirs, sums.dirs),
    ] {
        if stored != made {
            return Err(misplaced(
                "dirs",
                dir.id,
                &format!("its {name} {stored} is not its subtree's, {made}"),
            ));
        }
    }
    if dir.stored.newest != sums.newest {
        return Err(misplaced(
            "dirs",
            dir.id,
            &format!(
                "its max_mtime {} is not its subtree's newest, {}",
                dir.stored.newest, sums.newest
            ),
        ));
    }
    if let Some(parent) = open.last_mut() {
        parent.sums.subtree(&sums);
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

/// Holds each row of `scan_errors` to a directory of `dirs` and an entry's
/// name, as the reader holds one ([`error_dir`], [`error_name`]), and to a
/// name without a NUL, which no listing returns.
fn scan_errors(index: &Index) -> rusqlite::Result<()> {
    let mut stmt = index.db().prepare(
        "SELECT e.dir_id, e.name, d.id IS NOT NULL FROM scan_errors AS e \
         LEFT JOIN dirs AS d ON d.id = e.dir_id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let dir: u32 = row.get(0)?;
        error_dir(dir, row.get(2)?)?;
        if error_name(dir, row.get(1)?)?.contains(&0) {
            return Err(layout_error(format!(
                "scan_errors: a name directory {dir} listed holds a NUL byte"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
