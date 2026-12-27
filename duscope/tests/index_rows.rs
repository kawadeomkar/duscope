//! P5-SEC-04: a saved scan whose rows break the index's id layout (a parent
//! cycle, a directory its own parent, a subtree that ends before its
//! directory or past the scan) fails `top --files`, `tree` and `rescan
//! --incremental` with `index_corrupt`, exit 5, where `top --files` read for
//! ever before. Each index is a copy of a scan the test saved in its own
//! index directory, changed in a second index directory of the test's: an
//! index is never edited in place.
//!
//! A walk down the tree holds each directory's children to the layout as
//! it lists them, so `tree`, `render` and `diff` read each entry once and
//! fail where a row's ids do not nest, however its rows lie; and an
//! `n_entries` past the rows, or an id that no row holds, fails at once
//! rather than read each missing id.
//!
//! A verb checks the rows it reads, so one that never reaches a damaged row
//! may answer from the rows it did read; `scans --check` reads them all.
//!
//! `rescan --incremental` reads the saved rows only where the platform keeps
//! a change history (macOS's `FSEvents`); elsewhere it is `not_available`
//! before it reads them, and the incremental rescan's own read of the rows
//! is tested in duscope-core on every platform with a scripted history.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use rusqlite::Connection;
use serde_json::Value;

/// How long a verb may take on a six-entry scan before the test calls it a
/// hang.
const DEADLINE: Duration = Duration::from_secs(60);

/// `t` holding `root.txt` (id 1), `a` (2) holding `b` (3) holding `f` (4),
/// and `c` (5), saved in the test's index directory: its scan id. The root
/// holds a file beside its subdirectories, as most do: `tree` reads it
/// beside the root, and so the block of rows that holds `a`, which a cycle
/// takes out of the root's subdirectories (its `parent_id` points down).
fn saved(env: &TestEnv) -> String {
    saved_with(env, true)
}

/// The tree [`saved`] describes, its root's `root.txt` only with `root_file`
/// (without it, `a` is 1, `b` 2, `f` 3 and `c` 4): its scan id.
fn saved_with(env: &TestEnv, root_file: bool) -> String {
    let root = tree_root(env);
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::create_dir_all(root.join("c")).unwrap();
    if root_file {
        fs::write(root.join("root.txt"), [7; 100]).unwrap();
    }
    fs::write(root.join("a/b/f"), [7; 8192]).unwrap();
    scan_saved(env, &root)
}

/// Scans `root` and saves the scan in the test's index directory: its id.
fn scan_saved(env: &TestEnv, root: &Path) -> String {
    let out = env
        .cmd()
        .args(["scan", root.to_str().unwrap(), "--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let scan: Value = serde_json::from_slice(&out.stdout).unwrap();
    scan["scan"]["id"].as_str().unwrap().to_owned()
}

/// The root of the tree the tests save.
fn tree_root(env: &TestEnv) -> PathBuf {
    fs::canonicalize(env.tmp_dir()).unwrap().join("t")
}

/// A copy of saved scan `id` of [`saved`]'s tree in an index directory of
/// its own, `case`, changed by `sql`: the directory to pass as
/// `--index-dir`.
fn broken(env: &TestEnv, id: &str, case: &str, sql: &str) -> PathBuf {
    broken_ids(env, id, case, sql, &[(2, "a"), (3, "b"), (5, "c")])
}

/// [`broken`], for a tree whose directories below the root are `dirs`, the
/// ids `sql` names.
fn broken_ids(env: &TestEnv, id: &str, case: &str, sql: &str, dirs: &[(u32, &str)]) -> PathBuf {
    let dir = env.tmp_dir().join(case);
    let db = copy(env, id, &dir);
    // The ids the cases name.
    let names: Vec<(u32, Vec<u8>)> = db
        .prepare("SELECT id, name FROM dirs WHERE id > 0 ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let expected: Vec<(u32, Vec<u8>)> = dirs
        .iter()
        .map(|(id, name)| (*id, name.as_bytes().to_vec()))
        .collect();
    assert_eq!(names, expected);
    db.execute_batch(sql).unwrap();
    drop(db);
    dir
}

/// A copy of saved scan `id` in index directory `dir`, made if need be,
/// open to be changed.
fn copy(env: &TestEnv, id: &str, dir: &Path) -> Connection {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir.join("scans"))
        .unwrap();
    let name = format!("{id}.db");
    let file = dir.join("scans").join(&name);
    fs::copy(env.index_dir().join("scans").join(&name), &file).unwrap();
    Connection::open(&file).unwrap()
}

/// duscope's exit code and envelope for `args`, failing the test if it has
/// not answered within [`DEADLINE`].
fn answer(env: &TestEnv, index_dir: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let mut json = args.to_vec();
    json.push("--json");
    let (code, text, _) = run(env, index_dir, &json);
    let envelope = serde_json::from_slice(&text)
        .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&text)));
    (code, envelope)
}

/// duscope's exit code, stdout and stderr for `args` with `--index-dir
/// index_dir`, failing the test if it has not answered within
/// [`DEADLINE`].
fn run(env: &TestEnv, index_dir: &Path, args: &[&str]) -> (Option<i32>, Vec<u8>, Vec<u8>) {
    let stdout = index_dir.with_extension(format!("{}.out", args[0]));
    let stderr = index_dir.with_extension(format!("{}.err", args[0]));
    let mut child = env
        .cmd()
        .args(args)
        .arg("--index-dir")
        .arg(index_dir)
        .stdout(File::create(&stdout).unwrap())
        .stderr(File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let began = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if began.elapsed() > DEADLINE {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("{args:?} did not answer within {DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    (
        status.code(),
        fs::read(&stdout).unwrap(),
        fs::read(&stderr).unwrap(),
    )
}

/// Checks that `render` of the saved scan `id` with `args` fails with
/// `index_corrupt`, exit 5, which it says on stderr with `reported`, in SVG
/// and in PNG, and writes no picture.
fn render_is_index_corrupt(env: &TestEnv, dir: &Path, case: &str, args: &[&str], reported: &str) {
    for format in ["svg", "png"] {
        let picture = dir.with_extension(format);
        let mut render = vec![
            "render",
            "--format",
            format,
            "-o",
            picture.to_str().unwrap(),
        ];
        render.extend_from_slice(args);
        let (code, _, stderr) = run(env, dir, &render);
        let stderr = String::from_utf8_lossy(&stderr);
        assert_eq!(code, Some(5), "{case} {render:?}: {stderr}");
        let said = format!("cannot read the index {}", dir.display());
        assert!(
            stderr.contains(&said) && stderr.contains(reported),
            "{case} {render:?}: {stderr}"
        );
        assert!(!picture.exists(), "{case} {render:?}");
    }
}

/// Checks that `args` answers `index_corrupt`, exit 5, its message ending
/// in `reported`.
fn is_index_corrupt(env: &TestEnv, dir: &Path, case: &str, args: &[&str], reported: &str) {
    let (code, envelope) = answer(env, dir, args);
    assert_eq!(code, Some(5), "{case} {args:?}: {envelope}");
    assert_eq!(
        envelope["error"]["code"], "index_corrupt",
        "{case} {args:?}"
    );
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(message.ends_with(reported), "{case} {args:?}: {message}");
}

/// Saves the scan, breaks a copy of it with `sql`, and checks that each
/// verb that reads the broken row answers `index_corrupt` naming `reported`.
fn each_verb_is_index_corrupt(case: &str, sql: &str, reported: &str) {
    let env = TestEnv::new();
    let id = saved(&env);
    let dir = broken(&env, &id, case, sql);
    let corrupt = |args: &[&str]| is_index_corrupt(&env, &dir, case, args, reported);
    corrupt(&["top", "--files", "--scan", &id]);
    corrupt(&["tree", "--scan", &id]);
    corrupt(&["tree", "--scan", &id, "--depth", "5"]);
    if duscope_walk::fsevents::current_event_id().is_some() {
        corrupt(&["rescan", "--incremental", "--scan", &id]);
    } else {
        // No change history (Linux): refused before the rows are read.
        let (code, envelope) = answer(&env, &dir, &["rescan", "--incremental", "--scan", &id]);
        assert_eq!(code, Some(2), "{case}: {envelope}");
        assert_eq!(envelope["error"]["code"], "not_available", "{case}");
    }
}

#[test]
fn p5_sec_04_a_two_directory_cycle_is_index_corrupt() {
    // `a` and `b` each name the other their parent.
    each_verb_is_index_corrupt(
        "cycle",
        "UPDATE dirs SET parent_id = 3 WHERE id = 2",
        "dirs row 2: its parent_id 3 is not below its id",
    );
}

#[test]
fn p5_sec_04_a_directory_its_own_parent_is_index_corrupt() {
    each_verb_is_index_corrupt(
        "self-parent",
        "UPDATE dirs SET parent_id = 2 WHERE id = 2",
        "dirs row 2: its parent_id 2 is not below its id",
    );
}

#[test]
fn p5_sec_04_a_subtree_that_ends_before_its_directory_is_index_corrupt() {
    each_verb_is_index_corrupt(
        "last-before-id",
        "UPDATE dirs SET last_id = 1 WHERE id = 2",
        "dirs row 2: id <= files_end <= last_id < n_entries fails (files_end 2, last_id 1, \
         n_entries 6)",
    );
}

#[test]
fn p5_sec_04_a_subtree_that_ends_past_the_scan_is_index_corrupt() {
    each_verb_is_index_corrupt(
        "last-past-the-scan",
        "UPDATE dirs SET last_id = 6 WHERE id = 2",
        "dirs row 2: id <= files_end <= last_id < n_entries fails (files_end 2, last_id 6, \
         n_entries 6)",
    );
}

#[test]
fn p5_sec_04_scans_check_reports_rows_out_of_layout() {
    let env = TestEnv::new();
    let id = saved(&env);
    let check = ["scans", "--check", id.as_str()];
    // A copy with nothing changed passes.
    let clean = broken(&env, &id, "clean", "");
    let (code, envelope) = answer(&env, &clean, &check);
    assert_eq!(code, Some(0), "{envelope}");
    assert_eq!(envelope["entries"][0]["quick_check"], "ok");
    assert_eq!(envelope["entries"][0]["structurally_stale"], false);
    for (case, sql, reported) in [
        (
            "cycle",
            "UPDATE dirs SET parent_id = 3 WHERE id = 2",
            "dirs row 2: its parent_id 3 is not below its id",
        ),
        (
            "self-parent",
            "UPDATE dirs SET parent_id = 2 WHERE id = 2",
            "dirs row 2: its parent_id 2 is not below its id",
        ),
        (
            "last-before-id",
            "UPDATE dirs SET last_id = 1 WHERE id = 2",
            "dirs row 2: id <= files_end <= last_id < n_entries fails (files_end 2, last_id 1, \
             n_entries 6)",
        ),
        (
            "last-past-the-scan",
            "UPDATE dirs SET last_id = 6 WHERE id = 2",
            "dirs row 2: id <= files_end <= last_id < n_entries fails (files_end 2, last_id 6, \
             n_entries 6)",
        ),
        // A file's row, and what the reader's reading of a row refuses
        // beside the comparisons: the sweep holds rows to the same terms.
        (
            "file-self-parent",
            "UPDATE files SET parent_id = 4 WHERE id = 4",
            "files row 4: its parent_id 4 is not below its id",
        ),
        (
            "no-parent",
            "UPDATE dirs SET parent_id = NULL WHERE id = 2",
            "dirs row 2: its parent_id is NULL, which only the root's may be",
        ),
        // rusqlite names the value that does not fit: any message will do.
        (
            "negative-parent",
            "UPDATE dirs SET parent_id = -1 WHERE id = 2",
            "",
        ),
        // `n_entries` as the reader takes it: gone reads as 0.
        (
            "no-entry-count",
            "DELETE FROM scan_meta WHERE key = 'n_entries'",
            "dirs row 0: id <= files_end <= last_id < n_entries fails (files_end 1, last_id 5, \
             n_entries 0)",
        ),
    ] {
        let dir = broken(&env, &id, case, sql);
        is_index_corrupt(&env, &dir, case, &check, reported);
    }
}

#[test]
fn p5_sec_04_scans_check_reads_the_rows_and_not_an_index_over_them() {
    let env = TestEnv::new();
    let id = saved(&env);
    // `f` is made its own parent behind an index that still holds its old
    // parent, which `PRAGMA quick_check` does not compare with the table
    // and `SQLite` would answer from where the index covers a statement.
    let dir = broken(
        &env,
        &id,
        "hidden",
        "CREATE INDEX hide ON files (parent_id);
         PRAGMA writable_schema = ON;
         UPDATE sqlite_schema SET sql = 'CREATE INDEX hide ON files (name)' WHERE name = 'hide';
         PRAGMA writable_schema = RESET;
         UPDATE files SET parent_id = 4 WHERE id = 4;
         PRAGMA writable_schema = ON;
         UPDATE sqlite_schema SET sql = 'CREATE INDEX hide ON files (parent_id)'
             WHERE name = 'hide';
         PRAGMA writable_schema = RESET;",
    );
    is_index_corrupt(
        &env,
        &dir,
        "hidden",
        &["scans", "--check", &id],
        "files row 4: its parent_id 4 is not below its id",
    );
}

/// The promise of `SECURITY.md` ("Index files"): a verb that never reads a
/// damaged row answers from the rows it did read, and says nothing of the
/// damage. `a` and `b` name each other as parent, so no row names the root
/// as `a`'s parent, and the walk down the root's subdirectories (a root with
/// no file of its own) that `top` takes reads neither.
#[test]
fn p5_sec_04_a_verb_that_does_not_read_the_damaged_rows_answers_from_those_it_read() {
    let env = TestEnv::new();
    let id = saved_with(&env, false);
    let dir = broken_ids(
        &env,
        &id,
        "cut-off",
        "UPDATE dirs SET parent_id = 2 WHERE id = 1; UPDATE dirs SET parent_id = 1 WHERE id = 2",
        &[(1, "a"), (2, "b"), (4, "c")],
    );
    let (code, envelope) = answer(&env, &dir, &["top", "--scan", &id]);
    assert_eq!(code, Some(0), "{envelope}");
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["warnings"], Value::Array(Vec::new()));
    let root = tree_root(&env);
    let paths: Vec<&str> = envelope["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, [root.join("c").to_str().unwrap()]);
    // A verb that reads the rows reports them; `scans --check` reads them
    // all.
    let reported = "dirs row 1: its parent_id 2 is not below its id";
    is_index_corrupt(
        &env,
        &dir,
        "cut-off",
        &["top", "--files", "--scan", &id],
        reported,
    );
    is_index_corrupt(&env, &dir, "cut-off", &["scans", "--check", &id], reported);
    // `tree` lists the root's children whole, and finds that its
    // subdirectories leave out ids its subtree holds.
    is_index_corrupt(
        &env,
        &dir,
        "cut-off",
        &["tree", "--scan", &id, "--depth", "9"],
        "dirs row 0: the subtrees of its subdirectories do not fill its ids from files_end + 1 \
         to last_id (files_end 0, last_id 4)",
    );
}

/// A chain of directories, `chain/d01/d02/…/d19` with `f` in the last, so
/// that its ids are 0 for `chain`, 1 to 19 for `d01` to `d19` and 20 for
/// `f`, saved twice, `f` grown in between: the two scans' ids.
fn chain(env: &TestEnv) -> (String, String) {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("chain");
    let last = (1..20).fold(root.clone(), |dir, n| dir.join(format!("d{n:02}")));
    fs::create_dir_all(&last).unwrap();
    fs::write(last.join("f"), [7; 100]).unwrap();
    let old = scan_saved(env, &root);
    fs::write(last.join("f"), vec![7; 1 << 20]).unwrap();
    let new = scan_saved(env, &root);
    (old, new)
}

/// Every directory of a chain takes in every id after it as a file of its
/// own: rows that each keep `id <= files_end <= last_id < n_entries`, so
/// the reader takes each one, but that do not nest. A walk that took them
/// as written listed each directory again under every directory above it,
/// 2^19 times for `f`: `tree` and `diff` (whose rows were `f`, 2^19 times)
/// took time exponential in the rows, and `scans --check` passed the file.
#[test]
fn p5_sec_04_directories_whose_files_take_in_their_subdirectories_are_index_corrupt() {
    let env = TestEnv::new();
    let (old, new) = chain(&env);
    let dir = env.tmp_dir().join("overlap");
    for id in [&old, &new] {
        let db = copy(&env, id, &dir);
        let last: u32 = db
            .query_row("SELECT max(id) FROM files", [], |row| row.get(0))
            .unwrap();
        assert_eq!(last, 20, "the ids the case names");
        db.execute("UPDATE dirs SET files_end = 20, last_id = 20", [])
            .unwrap();
    }
    let reported = "dirs row 0: its files_end takes in id 1 as a file, which is not a file whose \
                    parent_id is 0";
    let corrupt = |args: &[&str], reported: &str| {
        is_index_corrupt(&env, &dir, "overlap", args, reported);
    };
    corrupt(&["tree", "--scan", &old, "--depth", "30"], reported);
    corrupt(&["diff", &old, &new, "--limit", "5"], reported);
    render_is_index_corrupt(&env, &dir, "overlap", &["--scan", &old], reported);
    corrupt(
        &["scans", "--check", &old],
        "dirs row 1: it is a directory that its parent's files_end, 20, takes in as a file",
    );
}

/// `b` takes in `c`, the directory beside its parent `a`, as a file of its
/// own, and its subtree ends past `a`'s: rows that each keep `id <=
/// files_end <= last_id < n_entries`. A view of `a` read past its last id,
/// so `tree t/a` listed `c` as `b`'s file, and `render t/a` looked up a
/// class past the end of its list: a panic, an abort in a release build.
#[test]
fn p5_sec_04_a_subtree_that_ends_past_its_parents_is_index_corrupt() {
    let env = TestEnv::new();
    let id = saved(&env);
    let case = "past-the-parent";
    let dir = broken(
        &env,
        &id,
        case,
        "UPDATE dirs SET files_end = 5, last_id = 5 WHERE id = 3",
    );
    let a = tree_root(&env).join("a");
    let a = a.to_str().unwrap();
    render_is_index_corrupt(
        &env,
        &dir,
        case,
        &[a, "--scan", &id],
        "dirs row 3: its parent_id 2 and last_id 5 put it outside the subtree of the entry 2, \
         which ends at 4",
    );
    is_index_corrupt(
        &env,
        &dir,
        case,
        &["tree", a, "--scan", &id, "--depth", "5"],
        "dirs row 2: the subtrees of its subdirectories do not fill its ids from files_end + 1 \
         to last_id (files_end 2, last_id 4)",
    );
    is_index_corrupt(
        &env,
        &dir,
        case,
        &["scans", "--check", &id],
        "dirs row 3: its last_id 5 is past its parent's, 4",
    );
}

/// `n_entries` past the rows. A walk over the ids read each missing one
/// with a query of its own, about 160 hours for `top --files --sort mtime`
/// and as long for `render`, and `scans --check` passed the file. A count
/// past the highest id + 1 is refused at open; a count that a row at its
/// last id keeps leaves ids out below it, and a walk stops at the first.
#[test]
fn p5_sec_04_an_entry_count_past_the_rows_is_index_corrupt() {
    let env = TestEnv::new();
    let id = saved(&env);
    let count = "UPDATE scan_meta SET value = 4294967295 WHERE key = 'n_entries'; \
                 UPDATE dirs SET last_id = 4294967294 WHERE id = 0;";
    // A copy of `c`'s row at the last id the count leaves, which nests
    // where the root's ids place it.
    let row_at_the_end = "CREATE TEMP TABLE moved AS SELECT * FROM dirs WHERE id = 5; \
                          UPDATE moved SET id = 4294967294, files_end = 4294967294, \
                          last_id = 4294967294; \
                          INSERT INTO dirs SELECT * FROM moved;";
    for (case, sql, reported) in [
        (
            "count",
            count.to_owned(),
            "scan_meta.n_entries 4294967295 is more than the highest id + 1 (6)",
        ),
        (
            "gap",
            format!("{count} {row_at_the_end}"),
            "no row of dirs or files has id 6, below n_entries 4294967295",
        ),
    ] {
        let dir = broken(&env, &id, case, &sql);
        for args in [
            &["top", "--files", "--sort", "mtime", "--scan", &id][..],
            &["by-type", "--scan", &id],
            &["scans", "--check", &id],
        ] {
            is_index_corrupt(&env, &dir, case, args, reported);
        }
        render_is_index_corrupt(&env, &dir, case, &["--scan", &id], reported);
    }
}

/// The message of `args`'s `index_corrupt` answer, exit 5.
fn corrupt_message(env: &TestEnv, dir: &Path, case: &str, args: &[&str]) -> String {
    let (code, envelope) = answer(env, dir, args);
    assert_eq!(code, Some(5), "{case} {args:?}: {envelope}");
    assert_eq!(
        envelope["error"]["code"], "index_corrupt",
        "{case} {args:?}"
    );
    envelope["error"]["message"].as_str().unwrap().to_owned()
}

/// `a`'s `last_id` takes in its sibling `c` and `c/g`: each row passes its
/// own check, and the verbs that read `a`'s ids as one range read `c`'s
/// rows as `a`'s, exit 0: `top --files t/a` listed `g` under a path that
/// does not exist, and `by-type` and `summary` counted it. Such a read
/// holds the directory's rows to the layout first; a walk (`top`, `tree`)
/// holds each directory's children as it lists them. The root's view,
/// whose ids are the scan's, answers as it did, each path held to its
/// parents' ids.
#[test]
fn p5_core_18_a_directory_whose_last_id_takes_in_its_siblings_is_index_corrupt() {
    let env = TestEnv::new();
    let root = tree_root(&env);
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::create_dir_all(root.join("c")).unwrap();
    fs::write(root.join("root.txt"), [7; 100]).unwrap();
    fs::write(root.join("a/b/f"), [7; 8192]).unwrap();
    fs::write(root.join("c/g"), vec![7; 65_536]).unwrap();
    let id = scan_saved(&env, &root);
    let case = "stretched";
    let dir = broken_ids(
        &env,
        &id,
        case,
        "UPDATE dirs SET last_id = 6 WHERE id = 2",
        &[(2, "a"), (3, "b"), (5, "c")],
    );
    let a = root.join("a");
    let a = a.to_str().unwrap();
    let reported = "dirs row 5: its parent_id 0 and last_id 6 put it outside the subtree of the \
                    entry 2, which ends at 6";
    for args in [
        &["top", "--files", a, "--scan", &id][..],
        &["top", a, "--scan", &id],
        &["by-type", a, "--scan", &id],
        &["summary", a, "--scan", &id],
        &["explain", a, "--scan", &id],
        &["tree", a, "--scan", &id],
    ] {
        let message = corrupt_message(&env, &dir, case, args);
        let walks = args[0] == "tree" || args[1] == a;
        assert!(message.ends_with(reported) || walks, "{args:?}: {message}");
    }
    corrupt_message(&env, &dir, case, &["scans", "--check", &id]);
    let (code, envelope) = answer(&env, &dir, &["top", "--files", "--scan", &id]);
    assert_eq!(code, Some(0), "{envelope}");
    let mut paths: Vec<&str> = envelope["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    paths.sort_unstable();
    let real = |path: &str| root.join(path).to_str().unwrap().to_owned();
    assert_eq!(paths, [real("a/b/f"), real("c/g"), real("root.txt")]);
}

/// `scans --check` holds each directory's stored totals, counts and newest
/// time to the rows of its subtree, `type_stats` to the files, each file's
/// kind and extension to the ones a scan writes, and each name below the
/// root to a name: a saved scan edited after its save fails at the first
/// row that breaks one, where it passed. The other verbs read the figures
/// as stored.
#[test]
fn p5_core_18_scans_check_holds_the_figures_to_the_rows() {
    let env = TestEnv::new();
    let id = saved(&env);
    for (case, sql, reported) in [
        (
            "total",
            "UPDATE dirs SET cum_allocated = cum_allocated + 1 WHERE id = 3",
            "dirs row 3: its cum_allocated ",
        ),
        (
            "count",
            "UPDATE dirs SET n_files = 7 WHERE id = 2",
            "dirs row 2: its n_files 7 is not its subtree's, 1",
        ),
        (
            "type-stats",
            "UPDATE type_stats SET n = n + 1",
            "type_stats: its row for ",
        ),
        (
            "nul",
            "UPDATE files SET name = X'660066' WHERE id = 4",
            "files row 4: its name holds a NUL byte",
        ),
    ] {
        let dir = broken(&env, &id, case, sql);
        let message = corrupt_message(&env, &dir, case, &["scans", "--check", &id]);
        assert!(message.contains(reported), "{case}: {message}");
        let (code, envelope) = answer(&env, &dir, &["summary", "--scan", &id]);
        assert_eq!(code, Some(0), "{case}: {envelope}");
    }
}

/// A row of `files` of kind `dir`, a name below the root that would name
/// another entry joined to a path, and a root with a `..` component are
/// each `index_corrupt` where a verb reads them: `top --files` listed the
/// first as a directory, and paths built from the others named entries
/// other than the rows describe.
#[test]
fn p5_core_18_rows_that_name_other_entries_are_index_corrupt() {
    let env = TestEnv::new();
    let id = saved(&env);
    let root = tree_root(&env);
    let parent = root.parent().unwrap().to_str().unwrap();
    for (case, sql, reported) in [
        (
            "kind-dir",
            "UPDATE files SET kind = 'dir' WHERE id = 4".to_owned(),
            "files row 4: its kind is dir, and files holds no directory".to_owned(),
        ),
        (
            "dot-dot",
            "UPDATE files SET name = CAST('..' AS BLOB) WHERE id = 4".to_owned(),
            "files row 4: its name is . or ..".to_owned(),
        ),
        (
            "slash",
            "UPDATE dirs SET name = CAST('x/y' AS BLOB) WHERE id = 3".to_owned(),
            "dirs row 3: its name holds a /".to_owned(),
        ),
        (
            "root",
            format!(
                "UPDATE scan_meta SET value = CAST('{parent}/t/../t' AS BLOB) WHERE key = 'root'"
            ),
            "holds a .. component".to_owned(),
        ),
    ] {
        let dir = broken(&env, &id, case, &sql);
        let message = corrupt_message(&env, &dir, case, &["top", "--files", "--scan", &id]);
        assert!(message.ends_with(&reported), "{case}: {message}");
    }
}

/// `root` holding `node_modules` (1) with `a.js` (2), and `src` (3) with
/// `Cargo.toml` (4), `big.bin` (5) and `target` (6) holding `obj.o` (7),
/// saved, and a copy whose `node_modules` has a `last_id` that takes in
/// `src`: the scan's id and the copy's index directory.
fn root_stretched(env: &TestEnv) -> (PathBuf, String, PathBuf) {
    let root = tree_root(env);
    fs::create_dir_all(root.join("node_modules")).unwrap();
    fs::create_dir_all(root.join("src/target")).unwrap();
    fs::write(root.join("node_modules/a.js"), [7; 4096]).unwrap();
    fs::write(root.join("src/big.bin"), vec![7; 1 << 20]).unwrap();
    fs::write(root.join("src/target/obj.o"), [7; 8192]).unwrap();
    fs::write(root.join("src/Cargo.toml"), []).unwrap();
    let id = scan_saved(env, &root);
    let dir = broken_ids(
        env,
        &id,
        "root-stretched",
        "UPDATE dirs SET last_id = 7 WHERE id = 1",
        &[(1, "node_modules"), (3, "src"), (6, "target")],
    );
    (root, id, dir)
}

/// Asked about the root, whose subtree is the scan's, a verb that reads
/// a directory's rows as a range of ids holds each row it reads to its
/// parent: `by-type`'s directory rules, `caches` and `export` read `src`
/// as part of `node_modules`, whose `last_id` takes it in, and answered
/// with `node_modules/src/target` as a cache and a path, exit 0.
#[test]
fn p5_core_18_asked_about_the_root_a_stretched_directory_is_index_corrupt() {
    let env = TestEnv::new();
    let (root, id, dir) = root_stretched(&env);
    let root = root.to_str().unwrap();
    let case = "root-stretched";
    let reported = "dirs row 3: its parent_id 0 is not 1, the directory whose subtree its id lies \
                    in";
    for args in [
        &["by-type", root, "--scan", &id][..],
        &["caches", root, "--min-size", "0", "--scan", &id],
    ] {
        let message = corrupt_message(&env, &dir, case, args);
        assert!(message.ends_with(reported), "{args:?}: {message}");
    }
    // The scan holds no owners, which qdirstat's format needs.
    for format in ["ndjson", "csv", "ncdu", "gpscan"] {
        let file = dir.with_extension(format!("export.{format}"));
        let file = file.to_str().unwrap();
        let args = [
            "export", root, "--scan", &id, "--format", format, "-o", file,
        ];
        let (code, stdout, stderr) = run(&env, &dir, &args);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(code, Some(5), "{format}: {said}");
        assert!(said.contains(reported), "{format}: {said}");
        assert!(!Path::new(file).exists(), "{format}");
    }
}

/// An export of a directory whose rows break the layout (`a`'s `last_id`
/// takes in its sibling `c`) is `index_corrupt`, exit 5, before it writes
/// anything: the tree formats said `a` was a file (`usage`, exit 2), and
/// the flat ones wrote a row of `a` before they failed.
#[test]
fn p5_core_18_export_of_a_directory_whose_rows_break_the_layout_is_index_corrupt() {
    let env = TestEnv::new();
    let root = tree_root(&env);
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::create_dir_all(root.join("c")).unwrap();
    fs::write(root.join("root.txt"), [7; 100]).unwrap();
    fs::write(root.join("a/b/f"), [7; 8192]).unwrap();
    fs::write(root.join("c/g"), vec![7; 65_536]).unwrap();
    let id = scan_saved(&env, &root);
    let case = "export-stretched";
    let dir = broken_ids(
        &env,
        &id,
        case,
        "UPDATE dirs SET last_id = 6 WHERE id = 2",
        &[(2, "a"), (3, "b"), (5, "c")],
    );
    let a = root.join("a");
    let a = a.to_str().unwrap();
    let reported = "dirs row 5: its parent_id 0 and last_id 6 put it outside the subtree of the \
                    entry 2, which ends at 6";
    // To a file: nothing written.
    for format in ["ncdu", "gpscan", "qdirstat", "ndjson", "csv"] {
        let file = dir.with_extension(format!("export.{format}"));
        let file = file.to_str().unwrap();
        let args = ["export", a, "--scan", &id, "--format", format, "-o", file];
        let (code, stdout, stderr) = run(&env, &dir, &args);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(code, Some(5), "{format}: {said}");
        assert!(said.contains(reported), "{format}: {said}");
        assert!(!Path::new(file).exists(), "{format}");
    }
    // To stdout: the error envelope alone (ndjson), or nothing (the
    // others, whose failure goes to stderr).
    for format in ["ndjson", "csv", "ncdu", "qdirstat"] {
        let args = ["export", a, "--scan", &id, "--format", format];
        let (code, stdout, stderr) = run(&env, &dir, &args);
        let stderr = String::from_utf8_lossy(&stderr);
        assert_eq!(code, Some(5), "{format}: {stderr}");
        if format == "ndjson" {
            let envelope: Value = serde_json::from_slice(&stdout)
                .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&stdout)));
            assert_eq!(envelope["error"]["code"], "index_corrupt", "{envelope}");
            let message = envelope["error"]["message"].as_str().unwrap();
            assert!(message.ends_with(reported), "{message}");
        } else {
            assert_eq!(String::from_utf8_lossy(&stdout), "", "{format}");
            assert!(stderr.contains(reported), "{format}: {stderr}");
        }
    }
}

/// Each row of `scan_errors` names a directory of `dirs`, and an entry by
/// a name a directory lists: one under a file, under an id no row holds,
/// or with a NUL or a `/` in its name fails `scans --check`, which passed
/// the first three, and the first two fail `explain --errors`, which named
/// an entry under a file, or under the root for an id no row holds.
#[test]
fn p5_core_18_scan_errors_rows_are_held_to_a_directory_and_a_name() {
    let env = TestEnv::new();
    let id = saved(&env);
    for (case, row, reported, explain) in [
        (
            "under-a-file",
            "4, CAST('x' AS BLOB)",
            "scan_errors: its row for dir_id 4 names no directory",
            true,
        ),
        (
            "under-no-row",
            "999, CAST('evil' AS BLOB)",
            "scan_errors: its row for dir_id 999 names no directory",
            true,
        ),
        (
            "nul",
            "2, X'610062'",
            "scan_errors: a name directory 2 listed holds a NUL byte",
            false,
        ),
        (
            "slash",
            "2, CAST('../../../etc' AS BLOB)",
            "scan_errors: a name directory 2 listed holds a /",
            false,
        ),
    ] {
        let dir = broken(
            &env,
            &id,
            case,
            &format!("INSERT INTO scan_errors (dir_id, name, errno) VALUES ({row}, 13)"),
        );
        let message = corrupt_message(&env, &dir, case, &["scans", "--check", &id]);
        assert!(message.ends_with(reported), "{case}: {message}");
        if explain {
            let message = corrupt_message(&env, &dir, case, &["explain", "--errors", &id]);
            assert!(message.ends_with(reported), "{case}: {message}");
        }
    }
    // A row naming a directory whose own row its parent's ids do not place
    // (`b`, 3, naming `c` as its parent though it lies in `a`'s ids): the
    // path explain --errors builds for it climbs through rows that break
    // the layout, and fails where it did not.
    let dir = broken(
        &env,
        &id,
        "under-a-misplaced-directory",
        "UPDATE dirs SET parent_id = 5 WHERE id = 3;
         INSERT INTO scan_errors (dir_id, name, errno) VALUES (3, CAST('x' AS BLOB), 13);",
    );
    let message = corrupt_message(
        &env,
        &dir,
        "under-a-misplaced-directory",
        &["explain", "--errors", &id],
    );
    assert!(
        message.ends_with("dirs row 3: its parent_id 5 is not below its id"),
        "{message}"
    );
}

/// v0.4.0 saved the root of an import as the file gave it: one with a `.`
/// component (`/srv/./imported`), or a relative `.` made absolute
/// (`/cwd/.`). Such a saved scan reads as the directory its root names,
/// where it was `index_corrupt` from the release that holds the root to a
/// path; a `..` component is still refused.
#[test]
fn p5_core_18_a_root_saved_with_dot_components_opens_as_its_directory() {
    let env = TestEnv::new();
    let id = saved(&env);
    let root = tree_root(&env);
    let parent = root.parent().unwrap().to_str().unwrap();
    let real = |path: &str| root.join(path).to_str().unwrap().to_owned();
    for (case, saved_root) in [
        ("inside", format!("{parent}/./t")),
        ("at-the-end", format!("{parent}/t/.")),
    ] {
        let dir = broken(
            &env,
            &id,
            case,
            &format!(
                "UPDATE scan_meta SET value = CAST('{saved_root}' AS BLOB) WHERE key = 'root';
                 UPDATE dirs SET name = CAST('{saved_root}' AS BLOB) WHERE id = 0;"
            ),
        );
        let (code, envelope) = answer(&env, &dir, &["summary", "--scan", &id]);
        assert_eq!(code, Some(0), "{case}: {envelope}");
        assert_eq!(envelope["result"]["path"], root.to_str().unwrap(), "{case}");
        let (code, envelope) = answer(&env, &dir, &["top", "--files", "--scan", &id]);
        assert_eq!(code, Some(0), "{case}: {envelope}");
        let mut paths: Vec<&str> = envelope["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        paths.sort_unstable();
        assert_eq!(paths, [real("a/b/f"), real("root.txt")], "{case}");
        let (code, envelope) = answer(&env, &dir, &["scans", "--check", &id]);
        assert_eq!(code, Some(0), "{case}: {envelope}");
        assert_eq!(envelope["entries"][0]["quick_check"], "ok", "{case}");
    }
}

/// A saved scan says `index_version` 2.2, and its excluded directory
/// counts nothing in its totals. A copy whose excluded directory counts its
/// own size in its totals and every total above it, as v0.4.0 wrote them,
/// is `index_corrupt`, exit 5, for `scans --check` and for `clean`'s plan
/// of the folder that holds it. The same copy marked 2.1, as v0.4.0 marked
/// it, opens and passes `scans --check`, and `clean` prices the folder as
/// from the saved scan.
#[test]
fn p5_core_18_a_saved_scans_excluded_totals_are_held_to_its_index_version() {
    let env = TestEnv::new();
    let root = tree_root(&env);
    fs::create_dir_all(root.join("app/cache")).unwrap();
    fs::write(root.join("app/main.rs"), [7; 3000]).unwrap();
    fs::write(root.join("app/cache/blob.bin"), vec![7; 9000]).unwrap();
    let out = env
        .cmd()
        .args(["scan", root.to_str().unwrap(), "--exclude", "app/cache"])
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let scan: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = scan["scan"]["id"].as_str().unwrap().to_owned();
    let (code, listed) = answer(&env, &env.index_dir(), &["scans"]);
    assert_eq!(code, Some(0), "{listed}");
    assert_eq!(listed["entries"][0]["index_version"], "2.2", "{listed}");
    let counts_its_own = "UPDATE dirs SET cum_apparent = cum_apparent + e.apparent, \
         cum_allocated = cum_allocated + e.allocated, \
         cum_du_compatible = cum_du_compatible + e.allocated \
         FROM (SELECT id, apparent, allocated FROM dirs WHERE flags & 3072 != 0) AS e \
         WHERE dirs.id <= e.id AND dirs.last_id >= e.id;";
    let as_2_2 = broken_ids(
        &env,
        &id,
        "as-2-2",
        counts_its_own,
        &[(1, "app"), (3, "cache")],
    );
    let as_2_1 = broken_ids(
        &env,
        &id,
        "as-2-1",
        &format!(
            "{counts_its_own} UPDATE scan_meta SET value = '2.1' WHERE key = 'index_version';"
        ),
        &[(1, "app"), (3, "cache")],
    );
    let (excluded, own): (u32, i64) = copy(&env, &id, &env.tmp_dir().join("read"))
        .query_row(
            "SELECT id, apparent FROM dirs WHERE flags & 3072 != 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(own > 0, "{own}");
    let reported = format!(
        "dirs row {excluded}: its cum_apparent {own} is not what the rows of its subtree make, \
         0: an excluded directory counts nothing in a file of index_version 2.2 or later"
    );
    let app = root.join("app");
    let app = app.to_str().unwrap();
    for args in [
        &["scans", "--check", &id][..],
        &["clean", app, "--scan", &id],
    ] {
        let message = corrupt_message(&env, &as_2_2, "as-2-2", args);
        assert!(message.ends_with(&reported), "{args:?}: {message}");
    }
    let (code, envelope) = answer(&env, &as_2_1, &["scans", "--check", &id]);
    assert_eq!(code, Some(0), "{envelope}");
    assert_eq!(envelope["entries"][0]["quick_check"], "ok");
    let (code, envelope) = answer(&env, &as_2_1, &["summary", "--scan", &id]);
    assert_eq!(code, Some(0), "{envelope}");
    let plan = |dir: &Path| {
        let (code, envelope) = answer(&env, dir, &["clean", app, "--scan", &id]);
        assert_eq!(code, Some(1), "{envelope}");
        assert_eq!(envelope["error"]["code"], "confirmation_required");
        envelope["result"]["plan"].clone()
    };
    assert_eq!(plan(&as_2_1), plan(&env.index_dir()));
}
