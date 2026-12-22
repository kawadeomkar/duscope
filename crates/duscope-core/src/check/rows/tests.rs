//! P5-CORE-18: `scans --check` holds the rows to their promises.

use std::path::Path;

use duscope_testkit::TestEnv;
use proptest::prelude::*;
use rusqlite::Connection;

use super::rows_keep_their_promises;
use crate::check::rows_keep_the_layout;
use crate::index::Index;
use crate::index::writer::totals::{every_case, tree, written};

/// What the checks make of the index at `file`: the layout's first, then
/// the promises'.
fn checked(file: &Path) -> Result<(), String> {
    let index = Index::open(file).map_err(|e| e.to_string())?;
    rows_keep_the_layout(&index).map_err(|e| e.to_string())?;
    rows_keep_their_promises(&index).map_err(|e| e.to_string())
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
