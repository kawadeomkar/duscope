//! P5-CORE-18: `scans --check` holds the rows to their promises.

use std::path::Path;

use duscope_testkit::TestEnv;
use proptest::prelude::*;
use rusqlite::Connection;

use super::{hold_totals, rows_keep_their_promises};
use crate::check::rows_keep_the_layout;
use crate::index::Index;
use crate::index::writer::totals::{every_case, marked, tree, written, written_as_before};

/// What the checks make of the index at `file`: the layout's first, then
/// the promises'.
fn checked(file: &Path) -> Result<(), String> {
    let index = Index::open(file).map_err(|e| e.to_string())?;
    rows_keep_the_layout(&index).map_err(|e| e.to_string())?;
    rows_keep_their_promises(&index).map_err(|e| e.to_string())
}

/// What `clean`'s hold of each directory's totals makes of the index at
/// `file`: the first directory it refuses, with why.
fn held(file: &Path) -> Result<(), String> {
    let index = Index::open(file).map_err(|e| e.to_string())?;
    let ids: Vec<u32> = index
        .db()
        .prepare("SELECT id FROM dirs ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for id in ids {
        hold_totals(&index, id).map_err(|e| format!("{id}: {e}"))?;
    }
    Ok(())
}

/// Each excluded directory's own sizes and stored totals in the index at
/// `file`, in id order.
fn excluded_rows(file: &Path) -> Vec<(u32, [i64; 2], [i64; 3])> {
    Connection::open(file)
        .unwrap()
        .prepare(
            "SELECT id, apparent, allocated, cum_apparent, cum_allocated, cum_du_compatible \
             FROM dirs WHERE flags & 3072 != 0 ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                [row.get(1)?, row.get(2)?],
                [row.get(3)?, row.get(4)?, row.get(5)?],
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A tree with two excluded directories, one in a subdirectory and one
/// beside it, a file in each read directory, and no total near 2^63.
fn two_excluded() -> Vec<crate::index::writer::totals::Node> {
    tree(&[
        (0, 0, 1, 0),
        (1, 4, 2, 0),
        (0, 4, 3, 0),
        (1, 5, 700, 1),
        (0, 5, 900, 0),
    ])
}

/// `file`'s last excluded directory, and every directory above it, given
/// its own size in their totals once more (`+`) or once less (`-`): the
/// other excluded directory counts as the writer counted it.
fn recount_the_last_excluded(file: &Path, sign: char) {
    let changed = Connection::open(file)
        .unwrap()
        .execute(
            &format!(
                "UPDATE dirs SET cum_apparent = cum_apparent {sign} e.apparent, \
                 cum_allocated = cum_allocated {sign} e.allocated, \
                 cum_du_compatible = cum_du_compatible {sign} e.allocated \
                 FROM (SELECT id, apparent, allocated FROM dirs WHERE flags & 3072 != 0 \
                   ORDER BY id DESC LIMIT 1) AS e \
                 WHERE dirs.id <= e.id AND dirs.last_id >= e.id"
            ),
            [],
        )
        .unwrap();
    assert!(changed >= 2, "{changed} rows");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Every index the writer writes passes, whatever its tree holds:
    /// links met in any order, clones, unreadable and excluded directories,
    /// and totals past 2^63 and 2^64.
    #[test]
    fn p5_core_18_scans_check_passes_every_index_the_writer_writes(
        picks in prop::collection::vec(
            (any::<u16>(), any::<u8>(), 1u16..5000, any::<u8>()),
            0..120,
        ),
        seed in any::<u64>(),
    ) {
        let env = TestEnv::new();
        let (_, _, file) = written(&tree(&picks), seed, &env.tmp_dir());
        prop_assert_eq!(checked(&file), Ok(()));
    }

    /// So does every index written as v0.4.0 and the releases before it
    /// wrote one, each excluded directory counting its own size, both in
    /// `scans --check` and in `clean`'s hold of each directory's totals.
    #[test]
    fn p5_core_18_scans_check_passes_every_index_an_earlier_release_wrote(
        picks in prop::collection::vec(
            (any::<u16>(), any::<u8>(), 1u16..5000, any::<u8>()),
            0..120,
        ),
        seed in any::<u64>(),
    ) {
        let env = TestEnv::new();
        let file = written_as_before(&tree(&picks), seed, &env.tmp_dir());
        prop_assert_eq!(checked(&file), Ok(()));
        prop_assert_eq!(held(&file), Ok(()));
    }
}

/// An index this release writes counts nothing of a directory the
/// excludes kept the scan out of: each such row keeps its own size and
/// stores totals of 0, its parent's totals leave it out, and both
/// `scans --check` and `clean`'s hold of each directory's totals pass it.
#[test]
fn p5_core_18_an_index_this_release_writes_counts_nothing_of_an_excluded_directory() {
    let env = TestEnv::new();
    let (_, _, file) = written(&every_case(), 1, &env.tmp_dir());
    let rows = excluded_rows(&file);
    assert!(rows.len() >= 2, "{rows:?}");
    for (id, own, totals) in rows {
        assert_eq!((own, totals), ([64, 4096], [0; 3]), "dirs row {id}");
    }
    assert_eq!(checked(&file), Ok(()));
    assert_eq!(held(&file), Ok(()));
}

/// An index v0.4.0 or an earlier release wrote counts an excluded
/// directory's own size in its totals and its parents', and passes both
/// checks as it stands: one written so, and the one v0.3.0 wrote
/// (`tests/fixtures/index/v2.1.db`, whose excluded container holds no
/// bytes of its own, so either rule reads it alike).
#[test]
fn p5_core_18_an_index_an_earlier_release_wrote_counts_an_excluded_directorys_own_size() {
    let env = TestEnv::new();
    let file = written_as_before(&every_case(), 1, &env.tmp_dir());
    let rows = excluded_rows(&file);
    assert!(rows.len() >= 2, "{rows:?}");
    for (id, own, totals) in rows {
        assert_eq!(
            (own, totals),
            ([64, 4096], [64, 4096, 4096]),
            "dirs row {id}"
        );
    }
    assert_eq!(checked(&file), Ok(()));
    assert_eq!(held(&file), Ok(()));
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/index/v2.1.db");
    let copy = env.tmp_dir().join("v2.1.db");
    std::fs::copy(fixture, &copy).unwrap();
    assert_eq!(excluded_rows(&copy), [(4, [0, 0], [0; 3])]);
    assert_eq!(checked(&copy), Ok(()));
    assert_eq!(held(&copy), Ok(()));
}

/// A 2.1 file holds one of the two rules throughout: an excluded directory
/// that counts its own size where the one before it counts nothing (in
/// its own totals and every total above it alike) is refused, and so is
/// one that counts nothing where the one before it counts its own size.
/// Each check refuses it at that directory's row; `clean`'s hold, which
/// reads one directory's subtree, refuses it in a directory that holds
/// both. (A file this release writes, marked 2.1 as a build before 2.2
/// marked one that counts nothing.)
#[test]
fn p5_core_18_a_file_whose_excluded_directories_count_two_ways_is_refused() {
    let env = TestEnv::new();
    let (_, _, now) = written(&two_excluded(), 1, &env.tmp_dir().join("now"));
    marked(&now, "2.1");
    let before = written_as_before(&two_excluded(), 1, &env.tmp_dir().join("before"));
    assert_eq!(
        excluded_rows(&now),
        [(4, [64, 4096], [0; 3]), (5, [64, 4096], [0; 3])]
    );
    assert_eq!(excluded_rows(&before)[1], (5, [64, 4096], [64, 4096, 4096]));
    for (file, sign) in [(&now, '+'), (&before, '-')] {
        assert_eq!((checked(file), held(file)), (Ok(()), Ok(())));
        recount_the_last_excluded(file, sign);
    }
    let counts_nothing = ": an excluded directory counts nothing in this file, as dirs row 4 does";
    let counts_its_own =
        ": an excluded directory counts its own size in this file, as dirs row 4 does";
    assert_eq!(
        checked(&now),
        Err(format!(
            "dirs row 5: its cum_apparent 64 is not what the rows of its subtree make, 0{counts_nothing}"
        ))
    );
    assert_eq!(
        held(&now),
        Err(format!(
            "0: dirs row 5: its cum_apparent 64 is not what the rows of its subtree make, 0{counts_nothing}"
        ))
    );
    assert_eq!(
        checked(&before),
        Err(format!(
            "dirs row 5: its cum_apparent 0 is not what the rows of its subtree make, 64{counts_its_own}"
        ))
    );
    assert!(
        held(&before).is_err_and(|e| e.starts_with("0: dirs row 5: its cum_apparent 0")),
        "{:?}",
        held(&before)
    );
    // Stored as neither rule makes it, an excluded directory is refused
    // with both figures.
    let neither = env.tmp_dir().join("neither.db");
    std::fs::copy(&now, &neither).unwrap();
    Connection::open(&neither)
        .unwrap()
        .execute("UPDATE dirs SET cum_apparent = 7 WHERE id = 4", [])
        .unwrap();
    assert_eq!(
        checked(&neither),
        Err(
            "dirs row 4: its cum_apparent 7 is not what the rows of its subtree make, 0, or 64 with \
             its own size"
                .to_owned()
        )
    );
}

/// What the file a reader opens says its `index_version` is, and what its
/// `scan_meta` row stores.
fn version(file: &Path) -> (String, String) {
    let index = Index::open(file).unwrap();
    let stored = index
        .db()
        .query_row(
            "SELECT value FROM scan_meta WHERE key = 'index_version'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    (index.version().to_owned(), stored)
}

/// The message with which a 2.2 file's excluded directory `id` is refused
/// for storing `apparent`, its own size, in its `cum_apparent`.
fn counts_its_own_in_2_2(id: u32, apparent: u64) -> String {
    format!(
        "dirs row {id}: its cum_apparent {apparent} is not what the rows of its subtree make, 0: \
         an excluded directory counts nothing in a file of index_version 2.2 or later"
    )
}

/// Every index this release writes says `index_version` 2.2, the first
/// whose excluded directories count nothing in their totals.
#[test]
fn p5_core_18_an_index_this_release_writes_says_2_2() {
    let env = TestEnv::new();
    assert_eq!(crate::index::INDEX_VERSION, "2.2");
    let (_, _, file) = written(&every_case(), 1, &env.tmp_dir());
    assert_eq!(version(&file), ("2.2".to_owned(), "2.2".to_owned()));
    assert_eq!(checked(&file), Ok(()));
}

/// A file marked 2.2 is held to counting nothing of an excluded directory
/// from its first row: one that counts its own size, in its totals and
/// every total above it, is refused at its row by `scans --check` and by
/// `clean`'s hold of a directory that holds it, though no other excluded
/// directory settled anything before it. An excluded directory whose own
/// size is 0 counts alike either way, and passes.
#[test]
fn p5_core_18_a_2_2_file_whose_excluded_directory_holds_totals_is_index_corrupt() {
    let env = TestEnv::new();
    let file = written_as_before(&two_excluded(), 1, &env.tmp_dir().join("before"));
    marked(&file, "2.2");
    assert_eq!(
        excluded_rows(&file),
        [
            (4, [64, 4096], [64, 4096, 4096]),
            (5, [64, 4096], [64, 4096, 4096])
        ]
    );
    assert_eq!(checked(&file), Err(counts_its_own_in_2_2(4, 64)));
    assert_eq!(
        held(&file),
        Err(format!("0: {}", counts_its_own_in_2_2(4, 64)))
    );
    // The last one alone counting its own size is refused at its row, the
    // first counting nothing as the file says.
    let (_, _, now) = written(&two_excluded(), 1, &env.tmp_dir().join("now"));
    recount_the_last_excluded(&now, '+');
    assert_eq!(checked(&now), Err(counts_its_own_in_2_2(5, 64)));
    assert_eq!(
        held(&now),
        Err(format!("0: {}", counts_its_own_in_2_2(5, 64)))
    );
    // v0.3.0's fixture marked 2.2: its excluded container holds no bytes
    // of its own.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/index/v2.1.db");
    let copy = env.tmp_dir().join("v2.1.db");
    std::fs::copy(fixture, &copy).unwrap();
    marked(&copy, "2.2");
    assert_eq!(excluded_rows(&copy), [(4, [0, 0], [0; 3])]);
    assert_eq!((checked(&copy), held(&copy)), (Ok(()), Ok(())));
}

/// The same rows in a file marked 2.1 or 2.0, as v0.4.0 and the releases
/// before it marked theirs, open and are held as before 2.2: to one rule
/// throughout, which the first excluded directory whose two readings
/// differ settles by what it stores. Each counting its own size passes;
/// the last counting nothing where the first counts its own size is
/// refused, naming the row that settled it. Marked 2.2, the same rows are
/// refused.
#[test]
fn p5_core_18_a_2_1_file_with_the_same_rows_opens_and_settles_as_before() {
    let env = TestEnv::new();
    let file = written_as_before(&two_excluded(), 1, &env.tmp_dir().join("before"));
    let mixed = env.tmp_dir().join("mixed.db");
    std::fs::copy(&file, &mixed).unwrap();
    recount_the_last_excluded(&mixed, '-');
    let counts_its_own =
        ": an excluded directory counts its own size in this file, as dirs row 4 does";
    for marking in ["2.2", "2.1", "2.0"] {
        marked(&file, marking);
        marked(&mixed, marking);
        assert_eq!(version(&file).0, marking);
        if marking == "2.2" {
            assert_eq!(checked(&file), Err(counts_its_own_in_2_2(4, 64)));
            continue;
        }
        assert_eq!((checked(&file), held(&file)), (Ok(()), Ok(())), "{marking}");
        assert_eq!(
            checked(&mixed),
            Err(format!(
                "dirs row 5: its cum_apparent 0 is not what the rows of its subtree make, \
                 64{counts_its_own}"
            )),
            "{marking}"
        );
        assert!(
            held(&mixed).is_err_and(|e| e.starts_with("0: dirs row 5: its cum_apparent 0")),
            "{marking}: {:?}",
            held(&mixed)
        );
    }
}

/// A later minor of 2 (2.3, 2.10) keeps what 2.2 records, as each minor
/// keeps what the ones before it record: rows whose excluded directories
/// count their own size, in a file marked so, are refused from the first
/// such row by `scans --check` and by `clean`'s hold, as in a file marked
/// 2.2.
#[test]
fn p5_core_18_a_later_minor_is_held_as_2_2_is() {
    let env = TestEnv::new();
    let file = written_as_before(&two_excluded(), 1, &env.tmp_dir().join("before"));
    for marking in ["2.3", "2.10"] {
        marked(&file, marking);
        assert_eq!(version(&file).0, marking);
        assert_eq!(
            checked(&file),
            Err(counts_its_own_in_2_2(4, 64)),
            "{marking}"
        );
        assert_eq!(
            held(&file),
            Err(format!("0: {}", counts_its_own_in_2_2(4, 64))),
            "{marking}"
        );
    }
}

/// Each promise broken alone, as an edit after the save or a writer that
/// got it wrong would leave it, fails the check at the row that breaks it.
#[test]
#[allow(clippy::too_many_lines)] // one case for each promise
fn p5_core_18_scans_check_refuses_each_broken_promise() {
    let env = TestEnv::new();
    let (_, _, file) = written(&every_case(), 1, &env.tmp_dir());
    assert_eq!(checked(&file), Ok(()));
    let deepest = "(SELECT max(id) FROM dirs)";
    let a_file = "(SELECT min(id) FROM files WHERE kind = 'file' AND ext = 'txt')";
    let cases: Vec<(String, &str)> = vec![
        (
            "UPDATE dirs SET cum_allocated = 1 << 40 WHERE id = 0".to_owned(),
            "dirs row 0: its cum_allocated 1099511627776 is not what the rows of its subtree make",
        ),
        (
            format!("UPDATE dirs SET cum_apparent = cum_apparent + 1 WHERE id = {deepest}"),
            "its cum_apparent",
        ),
        (
            "UPDATE dirs SET cum_du_compatible = cum_allocated WHERE id = \
             (SELECT max(id) FROM dirs WHERE cum_du_compatible != cum_allocated)"
                .to_owned(),
            "its cum_du_compatible",
        ),
        (
            "UPDATE dirs SET n_files = n_files + 1 WHERE id = 0".to_owned(),
            "dirs row 0: its n_files",
        ),
        (
            "UPDATE dirs SET n_dirs = n_dirs - 1 WHERE id = 0".to_owned(),
            "dirs row 0: its n_dirs",
        ),
        (
            "UPDATE dirs SET max_mtime = max_mtime + 1 WHERE id = 0".to_owned(),
            "dirs row 0: its max_mtime",
        ),
        (
            format!("UPDATE dirs SET depth = depth + 1 WHERE id = {deepest}"),
            "its depth",
        ),
        (
            "UPDATE type_stats SET n = n + 1 WHERE ext = 'bin'".to_owned(),
            "type_stats: its row for \"bin\" holds",
        ),
        (
            "DELETE FROM type_stats WHERE ext = 'txt'".to_owned(),
            "type_stats: it has no row for \"txt\"",
        ),
        (
            "INSERT INTO type_stats (ext, n, allocated, apparent) VALUES ('exe', 1, 0, 0)"
                .to_owned(),
            "type_stats: its row for \"exe\" holds 1 files",
        ),
        (
            format!("UPDATE files SET kind = 'dir' WHERE id = {a_file}"),
            "its kind \"dir\" is none a row of files holds",
        ),
        (
            format!("UPDATE files SET kind = 'block device' WHERE id = {a_file}"),
            "its kind \"block device\" is none a row of files holds",
        ),
        (
            format!("UPDATE files SET ext = 'bin' WHERE id = {a_file}"),
            "its ext \"bin\" is not its name's, \"txt\"",
        ),
        (
            format!("UPDATE files SET name = CAST('..' AS BLOB) WHERE id = {a_file}"),
            "its name is . or ..",
        ),
        (
            format!("UPDATE dirs SET name = CAST('a/b' AS BLOB) WHERE id = {deepest}"),
            "its name holds a /",
        ),
        (
            format!("UPDATE files SET name = X'610062' WHERE id = {a_file}"),
            "its name holds a NUL byte",
        ),
        (
            "UPDATE hardlinks SET first_id = first_id + 1".to_owned(),
            "hardlinks: the group whose first_id is",
        ),
        (
            "UPDATE hardlinks SET seen = seen + 1".to_owned(),
            "links seen and",
        ),
        (
            "UPDATE clones SET first_id = (SELECT max(id) FROM shared_members \
             WHERE clone_first = clones.first_id)"
                .to_owned(),
            "clones: the group whose first_id is",
        ),
    ];
    for (n, (change, want)) in cases.iter().enumerate() {
        let copy = env.tmp_dir().join(format!("changed-{n}.db"));
        std::fs::copy(&file, &copy).unwrap();
        let db = Connection::open(&copy).unwrap();
        assert!(
            db.execute(change, []).unwrap() > 0,
            "{change}: no row changed"
        );
        drop(db);
        let got = checked(&copy);
        assert!(
            got.as_ref().is_err_and(|e| e.contains(want)),
            "{change}: {got:?}, not {want:?}"
        );
    }
}

/// A tree of a directory and two files, one in each: `a-2.txt` (1) in the
/// root, `b-0.txt` (2) holding `a-1.bin` (3), no link, clone or total near
/// 2^63, written; and a copy of it changed by `sql`, which `checked` reads.
fn changed_small(env: &TestEnv, name: &str, sql: &str) -> Result<(), String> {
    let (_, _, file) = written(
        &tree(&[(0, 0, 1, 0), (1, 5, 700, 1), (0, 5, 900, 0)]),
        1,
        &env.tmp_dir().join(name),
    );
    assert_eq!(checked(&file), Ok(()));
    let rows: Vec<(u32, Vec<u8>)> = Connection::open(&file)
        .unwrap()
        .prepare("SELECT id, name FROM dirs UNION ALL SELECT id, name FROM files ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let names: Vec<&[u8]> = rows
        .iter()
        .skip(1)
        .map(|(_, name)| name.as_slice())
        .collect();
    assert_eq!(names, [&b"a-2.txt"[..], b"b-0.txt", b"a-1.bin"]);
    Connection::open(&file).unwrap().execute_batch(sql).unwrap();
    checked(&file)
}

/// A file marked a later link (flag bit 12), or charged none of its bytes,
/// is one of a hard-link or clone group whose first member comes before it
/// (`shared_members`, the group in `hardlinks` or `clones`): one that is
/// not hides its bytes from every total above it, and from `type_stats`,
/// and the rest of the rows, made to agree, passed the check. So does one
/// that is its own group's first member, its group's rows holding.
#[test]
fn p5_core_18_scans_check_refuses_a_file_uncharged_outside_its_groups() {
    let env = TestEnv::new();
    let later = "UPDATE files SET flags = flags | 4096, charged = 0 WHERE id = 1;
        UPDATE dirs SET cum_apparent = cum_apparent - f.apparent,
            cum_allocated = cum_allocated - f.allocated,
            cum_du_compatible = cum_du_compatible - f.allocated
            FROM (SELECT apparent, allocated FROM files WHERE id = 1) AS f WHERE dirs.id = 0;
        DELETE FROM type_stats WHERE ext = 'txt';";
    let not_a_link = "files row 1: it is a later link (flag bit 12) of no hard-link group whose \
                      first link comes before it";
    let not_a_clone = "files row 1: it is charged none of its bytes, and is neither a later link \
                       nor a clone of a group whose first member comes before it";
    for (case, sql, refused) in [
        ("later link", later.to_owned(), not_a_link),
        (
            "member of no group",
            format!("{later} INSERT INTO shared_members VALUES (1, 0, 0);"),
            not_a_link,
        ),
        (
            "later link, its own group's first",
            format!(
                "{later} INSERT INTO shared_members VALUES (1, 1, NULL);
                 INSERT INTO hardlinks VALUES (1, 1, 1, 2, 1);"
            ),
            not_a_link,
        ),
        (
            "uncharged",
            "UPDATE files SET charged = 0 WHERE id = 1;
             UPDATE dirs SET cum_allocated = cum_allocated - f.allocated
                 FROM (SELECT allocated FROM files WHERE id = 1) AS f WHERE dirs.id = 0;
             UPDATE type_stats SET allocated = 0 WHERE ext = 'txt';"
                .to_owned(),
            not_a_clone,
        ),
        (
            "uncharged member of no group",
            "UPDATE files SET charged = 0 WHERE id = 1;
             UPDATE dirs SET cum_allocated = cum_allocated - f.allocated
                 FROM (SELECT allocated FROM files WHERE id = 1) AS f WHERE dirs.id = 0;
             UPDATE type_stats SET allocated = 0 WHERE ext = 'txt';
             INSERT INTO shared_members VALUES (1, NULL, 0);"
                .to_owned(),
            not_a_clone,
        ),
        (
            "uncharged, its own clone group's first",
            "UPDATE files SET charged = 0 WHERE id = 1;
             UPDATE dirs SET cum_allocated = cum_allocated - f.allocated
                 FROM (SELECT allocated FROM files WHERE id = 1) AS f WHERE dirs.id = 0;
             UPDATE type_stats SET allocated = 0 WHERE ext = 'txt';
             INSERT INTO shared_members VALUES (1, NULL, 1);
             INSERT INTO clones VALUES (1, 1, 1);"
                .to_owned(),
            not_a_clone,
        ),
    ] {
        assert_eq!(
            changed_small(&env, case, &sql),
            Err(refused.to_owned()),
            "{case}"
        );
    }
}

/// No row holds a negative size: the writer stores sizes up to 2^63 - 1
/// (`st_size` and `st_blocks` are signed, and an import caps its sizes
/// there), and a negative one read as unsigned bits sums past 2^64 - 1.
#[test]
fn p5_core_18_scans_check_refuses_a_negative_size() {
    let env = TestEnv::new();
    for (case, sql, refused) in [
        (
            "file allocated",
            "UPDATE files SET allocated = -5 WHERE id = 3",
            "files row 3: its allocated -5 is negative",
        ),
        (
            "file apparent",
            "UPDATE files SET apparent = -5 WHERE id = 1",
            "files row 1: its apparent -5 is negative",
        ),
        (
            "directory allocated",
            "UPDATE dirs SET allocated = -1 WHERE id = 2",
            "dirs row 2: its allocated -1 is negative",
        ),
        (
            "directory apparent",
            "UPDATE dirs SET apparent = -1 WHERE id = 0",
            "dirs row 0: its apparent -1 is negative",
        ),
    ] {
        assert_eq!(
            changed_small(&env, case, sql),
            Err(refused.to_owned()),
            "{case}"
        );
    }
}

/// A file's kind is one a scan writes: `file`, `symlink` or `other` (every
/// release stores any kind it does not name as `other`).
#[test]
fn p5_core_18_scans_check_holds_a_files_kind_to_those_a_scan_writes() {
    let env = TestEnv::new();
    for kind in ["socket", "fifo", "char", "block", "unknown"] {
        assert_eq!(
            changed_small(
                &env,
                kind,
                &format!("UPDATE files SET kind = '{kind}' WHERE id = 1")
            ),
            Err(format!(
                "files row 1: its kind {kind:?} is none a row of files holds"
            )),
            "{kind}"
        );
    }
    assert_eq!(
        changed_small(
            &env,
            "other",
            "UPDATE files SET kind = 'other' WHERE id = 1"
        ),
        Ok(())
    );
}

/// The `SQLite` these tests run against is the one the build asked for, so
/// that CI's `sqlite-crates-io` job, which runs the hostile-index tests
/// with `LIBSQLITE3_FLAGS` set empty, tests the `SQLite` a crates.io build
/// compiles: `libsqlite3-sys`'s defaults, with full-text search, R-trees
/// and `dbstat`, whose modules a saved scan's schema could name. This
/// repository's flags (`.cargo/config.toml`) leave every one of them out.
#[test]
fn p5_core_18_the_sqlite_modules_are_those_the_build_asked_for() {
    let db = Connection::open_in_memory().unwrap();
    let modules: Vec<String> = db
        .prepare("SELECT name FROM pragma_module_list ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let defaults = ["dbstat", "fts3", "fts4", "fts5", "rtree"];
    let built: Vec<&str> = defaults
        .into_iter()
        .filter(|module| modules.iter().any(|m| m == module))
        .collect();
    let flags = option_env!("LIBSQLITE3_FLAGS").unwrap_or_default();
    if flags.trim().is_empty() {
        assert_eq!(built, defaults, "crates.io's build: {modules:?}");
    } else {
        assert_eq!(
            built,
            Vec::<&str>::new(),
            "this repository's build: {modules:?}"
        );
    }
}
