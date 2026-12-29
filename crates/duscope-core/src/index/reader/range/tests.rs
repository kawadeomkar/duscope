//! P5-CORE-31: the holds of range reads over a saved scan, and the damage
//! the verbs' tests do to a saved scan's pages so that a range read ends
//! early.

use std::path::Path;

use duscope_testkit::TestEnv;
use duscope_walk::{Attrs, MemProvider, WalkOptions};

use super::{Ascending, Held, Ids, Pass, SPAN, Span};
use crate::arena::Arena;
use crate::index::reader::Placed;
use crate::index::reader::tests::small_index;
use crate::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use crate::query::TreeView;
use crate::rollup::roll_up;

/// A varint of the file format at the start of `at`: its value and its
/// length.
fn varint(at: &[u8]) -> (i64, usize) {
    let mut value: u64 = 0;
    for (i, &byte) in at.iter().take(8).enumerate() {
        value = (value << 7) | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return (value.cast_signed(), i + 1);
        }
    }
    ((value << 8 | u64::from(at[8])).cast_signed(), 9)
}

/// The leaves of the rowid table `table` in the saved scan `file`, in key
/// order, each with the key of its first row, read from the table's root
/// page down as the file format lays the pages out (an interior page: its
/// type 0x05, its cells' count at 3, its rightmost child at 8, its cells'
/// offsets from 12, each cell a child's page number first; a leaf: its type
/// 0x0d, its cells' offsets from 8, each cell its payload's size and then
/// its key, two varints); and the file's page size.
pub(crate) fn leaves(file: &Path, table: &str) -> (Vec<(usize, i64)>, usize) {
    let db =
        rusqlite::Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let size: i64 = db
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap();
    let root: i64 = db
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .unwrap();
    drop(db);
    let bytes = std::fs::read(file).unwrap();
    let size = usize::try_from(size).unwrap();
    let number = |at: &[u8]| usize::try_from(u32::from_be_bytes(at[..4].try_into().unwrap()));
    let offset = |head: &[u8], at: usize| usize::from(u16::from_be_bytes([head[at], head[at + 1]]));
    let mut found = Vec::new();
    let mut todo = vec![usize::try_from(root).unwrap()];
    while let Some(page) = todo.pop() {
        let at = (page - 1) * size;
        let head = &bytes[at + usize::from(page == 1) * 100..at + size];
        match head[0] {
            0x0d => {
                let cells = offset(head, 3);
                assert!(cells > 0, "leaf {page} of {table} holds no row");
                let cell = &bytes[at + offset(head, 8)..];
                let (_, payload) = varint(cell);
                found.push((page, varint(&cell[payload..]).0));
            }
            0x05 => {
                let cells = offset(head, 3);
                // Children in key order, pushed last first.
                todo.push(number(&head[8..]).unwrap());
                for cell in (0..cells).rev() {
                    todo.push(number(&bytes[at + offset(head, 12 + 2 * cell)..]).unwrap());
                }
            }
            kind => panic!("page {page} of {table} is of type {kind:#x}"),
        }
    }
    (found, size)
}

/// The first leaf of `table` in the saved scan `file` whose first key lies
/// in `after + 1..=before` and whose leaf before it starts past `after`:
/// its page, its first key, and the file's page size.
fn leaf_after(file: &Path, table: &str, after: u32, before: u32) -> (usize, i64, usize) {
    let (leaves, size) = leaves(file, table);
    let (after, before) = (i64::from(after), i64::from(before));
    let Some(&[_, (page, first)]) = leaves
        .windows(2)
        .find(|pair| pair[0].1 > after && pair[1].1 <= before)
    else {
        panic!("no leaf of {table} starts in {after}..={before} after one past {after}")
    };
    (page, first, size)
}

/// Damages the saved scan `file` so that a read of `table`'s rows by a
/// range of ids that starts at or before `after` ends early, at an id no
/// greater than `before`, without an error: 0xa5 over the cells of the first
/// leaf of the table whose first key lies in `after + 1..=before` and whose
/// leaf before it holds a key past `after`, its header and its cells'
/// offsets left whole. The key of that leaf's first row then reads as a
/// huge id, past the range's end, where the file format's reader ends the
/// range; the leaf before it, where the range starts or has passed, is
/// whole. Returns that leaf's first key: the first id the read leaves out.
pub(crate) fn cut(file: &Path, table: &str, after: u32, before: u32) -> u32 {
    let (page, first, size) = leaf_after(file, table, after, before);
    let mut bytes = std::fs::read(file).unwrap();
    let at = (page - 1) * size;
    let content = usize::from(u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]));
    bytes[at + content..at + size].fill(0xa5);
    std::fs::write(file, bytes).unwrap();
    u32::try_from(first).unwrap()
}

/// Damages the saved scan `file` as [`cut`] does, at the same leaf, but in
/// one key alone: the key of the leaf's first row is rewritten to the
/// largest that its bytes can hold, past the range's end, its row whole.
/// A read of the whole table still reads every row, the one rekeyed
/// included; a read by a range of ids ends there. Returns the key the row
/// had: the first id the range read leaves out.
pub(crate) fn rekey(file: &Path, table: &str, after: u32, before: u32) -> u32 {
    let (page, first, size) = leaf_after(file, table, after, before);
    let mut bytes = std::fs::read(file).unwrap();
    let at = (page - 1) * size;
    let cell = at + usize::from(u16::from_be_bytes([bytes[at + 8], bytes[at + 9]]));
    let (_, payload) = varint(&bytes[cell..]);
    let (key, length) = varint(&bytes[cell + payload..]);
    assert_eq!(key, first);
    assert!(length < 9, "a key of {length} bytes");
    for byte in &mut bytes[cell + payload..cell + payload + length - 1] {
        *byte = 0xff;
    }
    bytes[cell + payload + length - 1] = 0x7f;
    let (rekeyed, _) = varint(&bytes[cell + payload..]);
    assert!(
        rekeyed > i64::from(before),
        "{rekeyed} is not past {before}"
    );
    std::fs::write(file, bytes).unwrap();
    u32::try_from(first).unwrap()
}

/// Damages the saved scan `file` at the leaf [`cut`] finds, in one key
/// alone: the key of the leaf's first row rewritten to `key`, below the
/// ids before it, in the same bytes (a varint of the file format may lead
/// with groups of zero), its row whole. A read by a range of ids that
/// reaches the leaf gives that row there, with its new key. Returns the
/// key the row had.
pub(crate) fn lower(file: &Path, table: &str, (after, before): (u32, u32), key: u8) -> u32 {
    let (page, first, size) = leaf_after(file, table, after, before);
    let mut bytes = std::fs::read(file).unwrap();
    let at = (page - 1) * size;
    let cell = at + usize::from(u16::from_be_bytes([bytes[at + 8], bytes[at + 9]]));
    let (_, payload) = varint(&bytes[cell..]);
    let (old, length) = varint(&bytes[cell + payload..]);
    assert_eq!(old, first);
    assert!(key < 0x80 && length < 9, "key {key} in {length} bytes");
    bytes[cell + payload..cell + payload + length - 1].fill(0x80);
    bytes[cell + payload + length - 1] = key;
    assert_eq!(varint(&bytes[cell + payload..]), (i64::from(key), length));
    std::fs::write(file, bytes).unwrap();
    u32::try_from(first).unwrap()
}

/// Damages the saved scan `file` so that a read of `table`'s rows by a
/// range of ids reads a leaf twice, in place of the leaf after it: of the
/// first two leaves in key order whose first keys lie past `after`, the
/// second's at or before `before`, the interior page that points to both
/// is rewritten to point to the first twice. Returns both leaves' first
/// keys: the first's, which the read gives twice, and the second's, which
/// it leaves out with the rest of its leaf.
pub(crate) fn twice(file: &Path, table: &str, (after, before): (u32, u32)) -> (u32, u32) {
    let (leaves, size) = leaves(file, table);
    let (after, before) = (i64::from(after), i64::from(before));
    let Some(&[(again, first), (instead, second)]) = leaves
        .windows(2)
        .find(|pair| pair[0].1 > after && pair[1].1 <= before)
    else {
        panic!("no two leaves of {table} start in {after} + 1..={before}")
    };
    let mut bytes = std::fs::read(file).unwrap();
    let pages = bytes.len() / size;
    let number = |at: usize, bytes: &[u8]| {
        usize::try_from(u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())).unwrap()
    };
    // Each interior page's pointers in key order: its cells' first four
    // bytes, then its rightmost child at 8.
    let pointer = (1..=pages).find_map(|page| {
        let at = (page - 1) * size;
        let head = at + usize::from(page == 1) * 100;
        if bytes[head] != 0x05 {
            return None;
        }
        let cells = usize::from(u16::from_be_bytes([bytes[head + 3], bytes[head + 4]]));
        let mut pointers: Vec<usize> = (0..cells)
            .map(|cell| {
                let offset = head + 12 + 2 * cell;
                at + usize::from(u16::from_be_bytes([bytes[offset], bytes[offset + 1]]))
            })
            .collect();
        pointers.push(head + 8);
        pointers.windows(2).find_map(|pair| {
            (number(pair[0], &bytes) == again && number(pair[1], &bytes) == instead)
                .then_some(pair[1])
        })
    });
    let pointer = pointer.unwrap_or_else(|| panic!("no interior page of {table} points to both"));
    bytes[pointer..pointer + 4].copy_from_slice(&u32::try_from(again).unwrap().to_be_bytes());
    std::fs::write(file, bytes).unwrap();
    (
        u32::try_from(first).unwrap(),
        u32::try_from(second).unwrap(),
    )
}

/// The error of a read of the ids from `first` to `last`, held by its
/// figures, that gave each id from `first` up to `reached` and no other:
/// one that a damaged page ended after `reached`.
pub(crate) fn ended(first: u32, last: u32, reached: u32) -> String {
    format!(
        "the rows of dirs and files from id {first} to {last} are not each id once: a read of \
         them gave {} rows of ids {first} to {reached} that add up to {}",
        reached - first + 1,
        (u64::from(first) + u64::from(reached)) * u64::from(reached - first + 1) / 2
    )
}

/// The root of the tests' saved scans.
pub(crate) const ROOT: &str = "/r";

/// A saved scan under `dir`: [`ROOT`] holds `big`, whose 400 files with
/// long names take many pages of `files`, then `small`, of one file, and
/// the empty `none`.
pub(crate) fn wide(dir: &Path) -> std::path::PathBuf {
    let mut tree = MemProvider::new(ROOT);
    for f in 0..400 {
        tree.file(format!("big/a-file-with-a-long-name-{f:04}.bin"), 100 + f);
    }
    tree.file("small/one", 10);
    tree.dir("none");
    small_index(dir, &tree, "abcdef012345", 1)
}

/// A saved scan under `dir` of a single file, `one.txt`, of 12 bytes, which
/// the scan stores as its root, id 0, with no directory row.
pub(crate) fn single(dir: &Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let one = std::fs::canonicalize(dir).unwrap().join("one.txt");
    std::fs::write(&one, b"twelve bytes").unwrap();
    scanned(&one, &dir.join("index"))
}

/// A saved scan of `root` on disk under `dir`: its file.
pub(crate) fn scanned(root: &Path, dir: &Path) -> std::path::PathBuf {
    let mut arena = Arena::new(Attrs::Basic);
    duscope_walk::walk(root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let meta = ScanMeta {
        scan_id: ScanId::new(b"scanned", 1, [0; 8]),
        root: root.as_os_str().as_encoded_bytes().to_vec(),
        root_as_given: root.as_os_str().as_encoded_bytes().to_vec(),
        started_at: 1,
        finished_at: 2,
        options: "{}".to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 4,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    };
    IndexWriter::write(&arena, &rollup, &meta, dir).unwrap();
    index_path(dir, &meta.scan_id)
}

/// The ids of the directory named `name`: its own and its `last_id`.
pub(crate) fn dir_of(index: &Index, name: &str) -> (u32, u32) {
    index
        .db()
        .query_row(
            "SELECT id, last_id FROM dirs WHERE name = ?1",
            [name.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// The `last_id` of directory `id` as its row holds it, read alone: the
/// reader's blocks refuse a damaged scan's rows.
pub(crate) fn last_of(index: &Index, id: u32) -> u32 {
    index
        .db()
        .query_row("SELECT last_id FROM dirs WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .unwrap()
}

/// Every row of the subtree of directory `base` through a [`Pass`]: the
/// ids it gave, or its error.
fn passed(index: &Index, base: u32) -> rusqlite::Result<Vec<u32>> {
    let last = if index.len() == 1 {
        0
    } else {
        last_of(index, base)
    };
    let db = index.db();
    let mut dirs = db
        .prepare(
            "SELECT id, parent_id, files_end, last_id FROM dirs \
             WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
        )
        .unwrap();
    let mut files = db
        .prepare("SELECT id, parent_id FROM files WHERE id BETWEEN ?1 AND ?2 ORDER BY id")
        .unwrap();
    let dirs = dirs.query_map([base, last], |row| {
        let id: u32 = row.get(0)?;
        let at = Placed {
            id,
            parent: row.get(1)?,
            dir: Some((row.get(2)?, row.get(3)?)),
        };
        Ok((at, id))
    })?;
    let files = files.query_map([base, last], |row| {
        let id: u32 = row.get(0)?;
        let at = Placed {
            id,
            parent: row.get(1)?,
            dir: None,
        };
        Ok((at, id))
    })?;
    Pass::new(index, base, last, dirs, files)?
        .map(|row| {
            row.map(|held| match held {
                Held::Dir(id) | Held::File(id) => id,
            })
        })
        .collect()
}

/// A pass over a subtree gives every id from its entry's to its `last_id`,
/// in order, from both tables: the root, a directory of many files, one of
/// one file and an empty one; a scan of a single file, whose root is the
/// file.
#[test]
fn p5_core_31_a_pass_gives_every_id_of_a_subtree_in_order() {
    let env = TestEnv::new();
    let index = Index::open(&wide(&env.tmp_dir().join("saved"))).unwrap();
    let every = |base: u32| (base..=index.node(base).last_id).collect::<Vec<_>>();
    for base in [
        0,
        dir_of(&index, "big").0,
        dir_of(&index, "small").0,
        dir_of(&index, "none").0,
    ] {
        assert_eq!(passed(&index, base).unwrap(), every(base), "{base}");
    }
    let single = Index::open(&single(&env.tmp_dir().join("one"))).unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(passed(&single, 0).unwrap(), [0]);
}

/// A read of `files` that a damaged page ends early fails the pass at the
/// first id it did not reach, after giving the ids before it; so does an id
/// no row holds, and a row whose parent is not the directory whose ids
/// take it in.
#[test]
fn p5_core_31_a_pass_cut_short_fails_at_the_first_id_it_did_not_reach() {
    let env = TestEnv::new();
    let file = wide(&env.tmp_dir().join("saved"));
    let (big, last) = dir_of(&Index::open(&file).unwrap(), "big");
    let first = cut(&file, "files", big + 1, last - 1);
    let index = Index::open(&file).unwrap();
    let err = passed(&index, big).unwrap_err().to_string();
    assert!(
        err.contains(&format!("no row of dirs or files has id {first},")),
        "{err}"
    );
    let err = passed(&index, 0).unwrap_err().to_string();
    assert!(
        err.contains(&format!("no row of dirs or files has id {first},")),
        "{err}"
    );
    let file = wide(&env.tmp_dir().join("gap"));
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute("DELETE FROM files WHERE id = ?1", [big + 7])
        .unwrap();
    drop(db);
    let index = Index::open(&file).unwrap();
    let err = passed(&index, big).unwrap_err().to_string();
    assert!(err.contains(&format!("has id {}", big + 7)), "{err}");
    let file = wide(&env.tmp_dir().join("parent"));
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute("UPDATE files SET parent_id = 0 WHERE id = ?1", [big + 7])
        .unwrap();
    drop(db);
    let index = Index::open(&file).unwrap();
    let err = passed(&index, 0).unwrap_err().to_string();
    assert!(
        err.contains(&format!(
            "files row {}: its parent_id 0 is not {big}",
            big + 7
        )),
        "{err}"
    );
}

/// A pass over the directories alone holds each one's id where the one
/// before puts it: an honest scan passes, a directory left out fails at
/// its id.
#[test]
fn p5_core_31_a_pass_over_the_directories_holds_every_directory_id() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new(ROOT);
    for d in ["a/b", "a/c/d", "e", "f/g"] {
        tree.file(format!("{d}/x"), 1);
    }
    tree.dir("h");
    let file = small_index(&env.tmp_dir().join("saved"), &tree, "abcdef012345", 1);
    let dirs = |index: &Index, base: u32| -> rusqlite::Result<usize> {
        let last = last_of(index, base);
        let mut ids = Ids::dirs_only(index, base, last)?;
        let mut stmt = index
            .db()
            .prepare(
                "SELECT id, parent_id, files_end, last_id FROM dirs \
                 WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
            )
            .unwrap();
        let mut rows = stmt.query([base, last])?;
        let mut n = 0;
        while let Some(row) = rows.next()? {
            ids.hold(&Placed {
                id: row.get(0)?,
                parent: row.get(1)?,
                dir: Some((row.get(2)?, row.get(3)?)),
            })?;
            n += 1;
        }
        ids.done()?;
        Ok(n)
    };
    let index = Index::open(&file).unwrap();
    assert_eq!(dirs(&index, 0).unwrap(), 9);
    let (a, _) = dir_of(&index, "a");
    assert_eq!(dirs(&index, a).unwrap(), 4);
    let (c, _) = dir_of(&index, "c");
    drop(index);
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute("DELETE FROM dirs WHERE id = ?1", [c]).unwrap();
    drop(db);
    let index = Index::open(&file).unwrap();
    for base in [0, a] {
        let err = dirs(&index, base).unwrap_err().to_string();
        assert!(err.contains(&format!("has id {c},")), "{base}: {err}");
    }
    // A directory whose files_end takes in the directory after it: the
    // pass is refused at the directory, naming the one it takes in.
    let file = small_index(&env.tmp_dir().join("taken"), &tree, "abcdef012345", 1);
    let index = Index::open(&file).unwrap();
    let ((a, _), (b, _)) = (dir_of(&index, "a"), dir_of(&index, "b"));
    drop(index);
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute("UPDATE dirs SET files_end = ?1 WHERE id = ?2", [b, a])
        .unwrap();
    drop(db);
    let index = Index::open(&file).unwrap();
    let err = dirs(&index, 0).unwrap_err().to_string();
    assert!(
        err.contains(&format!(
            "dirs row {a}: its files_end takes in id {b} as a file, which is not a file whose \
             parent_id is {a}"
        )),
        "{err}"
    );
}

/// A whole read's keys must each lie above the one before.
#[test]
fn p5_core_31_a_whole_read_holds_its_keys_ascending() {
    let mut keys = Ascending::new("hardlinks");
    keys.hold((1_i64, 5_i64)).unwrap();
    keys.hold((1, 6)).unwrap();
    keys.hold((2, 0)).unwrap();
    let err = keys.hold((2, 0)).unwrap_err().to_string();
    assert!(
        err.contains("hardlinks: a read of the whole table in key order gave the key (2, 0)"),
        "{err}"
    );
    let mut ids = Ascending::new("shared_members");
    ids.hold(3_u32).unwrap();
    assert!(ids.hold(2).is_err());
}

/// The figures of a read that gave the ids `dirs` of `dirs` and `files` of
/// `files`, taken as a statement takes them ([`SPAN`]) from crafted tables
/// whose ids may repeat or lie outside a range, as a damaged or crafted
/// file's pages can give them; the same as those of the ids given one at a
/// time ([`Span::add`]).
fn figures(dirs: &[i64], files: &[i64]) -> Span {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    let (mut read, mut added) = (Span::default(), Span::default());
    for (table, ids) in [("dirs", dirs), ("files", files)] {
        db.execute(&format!("CREATE TABLE {table} (id INTEGER)"), [])
            .unwrap();
        for &id in ids {
            db.execute(&format!("INSERT INTO {table} VALUES (?1)"), [id])
                .unwrap();
            added.add(id);
        }
        let span = db
            .query_row(&format!("SELECT {SPAN} FROM {table}"), [], |row| {
                Span::of(row, 0)
            })
            .unwrap();
        read = read.and(span);
    }
    assert_eq!(read, added);
    read
}

/// The error of the figures `span` held to the ids from `first` to `last`:
/// the layout's, which a reader answers `IndexCorrupt`.
fn refused(span: Span, first: u32, last: u32) -> String {
    let err = span.hold(first, last).unwrap_err();
    assert!(
        matches!(&err, rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::DatabaseCorrupt),
        "{err:?}"
    );
    err.to_string()
}

/// The figures of each id of a range once, in either table, hold: a
/// subtree's, a directory's alone, a file's alone, and those of the
/// largest ids a scan can have, whose sum the figures add up within.
#[test]
fn p5_core_31_the_figures_of_each_id_once_hold() {
    figures(&[10, 13], &[11, 12, 14]).hold(10, 14).unwrap();
    figures(&[7], &[]).hold(7, 7).unwrap();
    figures(&[], &[0]).hold(0, 0).unwrap();
    let top = i64::from(u32::MAX);
    figures(&[top - 1], &[top])
        .hold(u32::MAX - 1, u32::MAX)
        .unwrap();
}

/// A read that left ids out, as one a damaged page ends early does, fails
/// its figures: fewer rows, which add up to less; so does a read of no row.
#[test]
fn p5_core_31_the_figures_of_a_read_with_a_gap_fail() {
    let err = refused(figures(&[10], &[11, 13, 14]), 10, 14);
    assert!(
        err.contains(
            "the rows of dirs and files from id 10 to 14 are not each id once: a read of them \
             gave 4 rows of ids 10 to 14 that add up to 48, where each id once is 5 rows that \
             add up to 60"
        ),
        "{err}"
    );
    let err = refused(figures(&[], &[]), 3, 5);
    assert!(err.contains("gave 0 rows of no id, where"), "{err}");
}

/// A read that gave an id below the range fails its least id, though its
/// count, greatest id and sum are each id's once.
#[test]
fn p5_core_31_the_figures_of_a_read_with_an_id_below_the_range_fail() {
    let err = refused(figures(&[9], &[12, 12, 13, 14]), 10, 14);
    assert!(
        err.contains("gave 5 rows of ids 9 to 14 that add up to 60, where each id once is 5"),
        "{err}"
    );
}

/// A read that gave an id above the range fails its greatest id, though
/// its count, least id and sum are each id's once. A range read of the
/// file format ends at the first key past its end, so only a crafted read
/// gives one: the figures do not count on it.
#[test]
fn p5_core_31_the_figures_of_a_read_with_an_id_above_the_range_fail() {
    let err = refused(figures(&[10], &[11, 11, 13, 15]), 10, 14);
    assert!(
        err.contains("gave 5 rows of ids 10 to 15 that add up to 60, where each id once is 5"),
        "{err}"
    );
}

/// A read whose ids repeat to more rows than the range has ids fails its
/// count, though its least and greatest ids and its sum are each id's
/// once.
#[test]
fn p5_core_31_the_figures_of_a_read_whose_ids_repeat_to_more_rows_fail() {
    let err = refused(
        figures(&[10, 20], &[13, 14, 13, 14, 13, 14, 13, 14, 13, 14]),
        10,
        20,
    );
    assert!(
        err.contains(
            "gave 12 rows of ids 10 to 20 that add up to 165, where each id once is 11 rows \
             that add up to 165"
        ),
        "{err}"
    );
}

/// A read that gave an id twice in place of another, as one that reads a
/// page twice in place of the next does, fails its sum, though its count
/// and least and greatest ids are each id's once.
#[test]
fn p5_core_31_the_figures_of_a_read_whose_id_comes_in_place_of_another_fail() {
    let err = refused(figures(&[10], &[11, 11, 13, 14]), 10, 14);
    assert!(
        err.contains("gave 5 rows of ids 10 to 14 that add up to 59, where each id once is 5"),
        "{err}"
    );
}

/// What the figures do not hold: ids that repeat in pairs that balance, one
/// above and one below each id they take the place of, inside the range,
/// give each id's figures once. Only a crafted file gives such a read; its
/// sums are of rows inside the range, no more of them than it has ids.
#[test]
fn p5_core_31_the_figures_pass_ids_that_repeat_in_pairs_that_balance() {
    figures(&[10], &[12, 12, 12, 14]).hold(10, 14).unwrap();
}
