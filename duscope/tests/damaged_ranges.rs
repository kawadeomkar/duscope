//! P5-CORE-31: a verb that reads a saved scan's rows by a range of ids
//! fails `index_corrupt` (exit 5) where a damaged page or key ends the read
//! early, or gives a row in place of another, before it answers from the
//! rows it read: `by-type` of a
//! directory (and the MCP server's `duscope_by_type`), `top --files` with a
//! kind, `export` of a directory's hard links, and `clean`'s plan. The
//! damage is done to a real save, at a leaf of the table the test finds in
//! it. The same scan, whole, answers: a directory of many files, one of a
//! single file, an empty one, one file, and a scan of a single file.
//! `clean`'s plan and `export` hold each row they read, so they also fail
//! on ids that repeat in pairs that balance, which the four figures the
//! verbs that only add rows up hold let through.
//!
//! `clean` refuses a plan when what it reads of the saved scan is
//! damaged, and so does `duscope_delete`: where the damage hides an item's
//! row, too, by its handle and by its path. `explain` refuses it wherever
//! its reads fail, and `scans --check` refuses a value no scan writes.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use duscope_testkit::TestEnv;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

/// A saved scan of a tree on disk: `big/`, 600 files with long names,
/// whose rows take many pages of `files`; `linked/a/`, 700 files, and
/// `linked/b/`, a second link of each, whose rows take many pages of
/// `shared_members`; `one/`, a directory of one file; and the empty
/// `empty/`. The tree's root, the scan's id and its file.
fn saved(env: &TestEnv) -> (PathBuf, String, PathBuf) {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for dir in ["big", "linked/a", "linked/b", "one", "empty"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for f in 0..600 {
        let name = format!("a-file-with-a-long-name-{f:04}.txt");
        fs::write(root.join("big").join(name), vec![b'x'; f % 7 + 1]).unwrap();
    }
    for f in 0..700 {
        let name = format!("f{f:04}.bin");
        fs::write(root.join("linked/a").join(&name), b"x").unwrap();
        fs::hard_link(
            root.join("linked/a").join(&name),
            root.join("linked/b").join(&name),
        )
        .unwrap();
    }
    fs::write(root.join("one/x.rs"), b"fn main() {}").unwrap();
    let id = save(env, &root);
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    assert!(file.is_file(), "{}", file.display());
    (root, id, file)
}

/// Saves a scan of `path`; its id.
fn save(env: &TestEnv, path: &Path) -> String {
    let out = env
        .cmd()
        .args(["scan", path.to_str().unwrap(), "--save", "--json"])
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

/// The id and `last_id` of the directory of the saved scan `file` at
/// `rel`, a path of names below its root.
fn ids_of(file: &Path, rel: &str) -> (u32, u32) {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut at: (u32, u32) = db
        .query_row("SELECT id, last_id FROM dirs WHERE id = 0", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    for name in rel.split('/') {
        at = db
            .query_row(
                "SELECT id, last_id FROM dirs WHERE parent_id = ?1 AND name = ?2",
                rusqlite::params![at.0, name.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
    }
    at
}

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
/// order, each with the key of its first row, and the file's page size:
/// read from the table's root page down as `SQLite`'s file format lays the
/// pages out (an interior page: its type 0x05, its cells' count at 3, its
/// rightmost child at 8, its cells' offsets from 12, each cell a child's
/// page number first; a leaf: its type 0x0d, its cells' offsets from 8,
/// each cell its payload's size and then its key, two varints).
fn leaves(file: &Path, table: &str) -> (Vec<(usize, i64)>, usize) {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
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
    let bytes = fs::read(file).unwrap();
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
                let cell = &bytes[at + offset(head, 8)..];
                let (_, payload) = varint(cell);
                found.push((page, varint(&cell[payload..]).0));
            }
            0x05 => {
                // Children in key order, pushed last first.
                todo.push(number(&head[8..]).unwrap());
                for cell in (0..offset(head, 3)).rev() {
                    todo.push(number(&bytes[at + offset(head, 12 + 2 * cell)..]).unwrap());
                }
            }
            kind => panic!("page {page} of {table} is of type {kind:#x}"),
        }
    }
    (found, size)
}

/// How a leaf is damaged: 0xa5 over its cells, its header and its cells'
/// offsets left whole, so that its first row's key reads as a huge id; or
/// that key alone rewritten to the largest its bytes hold, the row whole,
/// which a read of the whole table still reads; or that key rewritten to 1
/// in the same bytes, which a read by a range of ids gives in place of the
/// row's own id, and does not end.
#[derive(Debug, Clone, Copy)]
enum Damage {
    Cells,
    Key,
    Below,
}

/// Damages the saved scan `file` so that a read of `table`'s rows by a
/// range of ids from at or before `after` ends early, at an id no greater
/// than `before`, without an error: `damage` done to the first leaf whose
/// first key lies in `after + 2..=before`, so that the read starts in a
/// leaf before it. Returns that leaf's first key, the first id the read
/// leaves out.
fn cut(file: &Path, table: &str, (after, before): (u32, u32), damage: Damage) -> u32 {
    let (leaves, size) = leaves(file, table);
    let (after, before) = (i64::from(after), i64::from(before));
    let Some(&(page, first)) = leaves
        .iter()
        .skip(1)
        .find(|&&(_, first)| first > after + 1 && first <= before)
    else {
        panic!("no leaf of {table} starts in {after} + 2..={before}")
    };
    let mut bytes = fs::read(file).unwrap();
    let at = (page - 1) * size;
    match damage {
        Damage::Cells => {
            let content = usize::from(u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]));
            bytes[at + content..at + size].fill(0xa5);
        }
        Damage::Key => {
            let cell = at + usize::from(u16::from_be_bytes([bytes[at + 8], bytes[at + 9]]));
            let (_, payload) = varint(&bytes[cell..]);
            let (_, length) = varint(&bytes[cell + payload..]);
            let key = cell + payload;
            bytes[key..key + length - 1].fill(0xff);
            bytes[key + length - 1] = 0x7f;
            assert!(varint(&bytes[key..]).0 > before);
        }
        Damage::Below => {
            let cell = at + usize::from(u16::from_be_bytes([bytes[at + 8], bytes[at + 9]]));
            let (_, payload) = varint(&bytes[cell..]);
            let (_, length) = varint(&bytes[cell + payload..]);
            let key = cell + payload;
            bytes[key..key + length - 1].fill(0x80);
            bytes[key + length - 1] = 0x01;
            assert_eq!(varint(&bytes[key..]), (1, length));
        }
    }
    fs::write(file, bytes).unwrap();
    u32::try_from(first).unwrap()
}

/// The error of a read of the ids from `first` to `last`, held by its
/// figures, that a damaged page ended after `reached`.
fn ended(first: u32, last: u32, reached: u32) -> String {
    format!(
        "the rows of dirs and files from id {first} to {last} are not each id once: a read of \
         them gave {} rows of ids {first} to {reached} that add up to {}",
        reached - first + 1,
        (u64::from(first) + u64::from(reached)) * u64::from(reached - first + 1) / 2
    )
}

/// `duscope ARGS --json` against the scan `id`.
fn run(env: &TestEnv, id: &str, args: &[&str]) -> Output {
    env.cmd()
        .args(args)
        .args(["--scan", id, "--json"])
        .output()
        .unwrap()
}

/// The envelope `out` wrote.
fn envelope(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

/// `out` failed as a damaged index does: exit 5, `index_corrupt`. Its
/// message.
fn refused(out: &Output) -> String {
    let value = envelope(out);
    assert_eq!(out.status.code(), Some(5), "{value}");
    assert_eq!(value["error"]["code"], "index_corrupt", "{value}");
    value["error"]["message"].as_str().unwrap().to_owned()
}

/// `out` failed as a damaged index does ([`refused`]), its message naming
/// `what`.
fn corrupt(out: &Output, what: &str) {
    let message = refused(out);
    assert!(message.contains(what), "{what}: {message}");
}

/// `out` answered, exit `exit`: its envelope.
fn answered(out: &Output, exit: i32) -> Value {
    let value = envelope(out);
    assert_eq!(out.status.code(), Some(exit), "{value}");
    value
}

/// Each class's file count in a `by-type` envelope, by class.
fn classes(value: &Value) -> Vec<(String, u64)> {
    value["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["class"].as_str().unwrap().to_owned(),
                e["file_count"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// `by-type` of a directory and `top --files --type file` of it, whose
/// reads of `files` a damaged page ends early, fail `index_corrupt` where
/// they answered from the files before it; whole, they count every file,
/// as they do under a directory of one file, an empty one, and one file.
#[test]
fn p5_core_31_by_type_and_a_count_of_a_directory_cut_short_fail() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let big = root.join("big");
    let at = |rel: &str| root.join(rel).to_str().unwrap().to_owned();
    for (rel, files) in [("big", 600), ("one", 1), ("empty", 0), ("one/x.rs", 1)] {
        let by_type = answered(&run(&env, &id, &["by-type", &at(rel)]), 0);
        let counted: u64 = classes(&by_type).iter().map(|(_, n)| n).sum();
        assert_eq!(counted, files, "{rel}: {by_type}");
        let top = answered(
            &run(&env, &id, &["top", "--files", "--type", "file", &at(rel)]),
            0,
        );
        assert_eq!(top["total_count"], files, "{rel}: {top}");
    }
    let (first, last) = ids_of(&file, "big");
    let left_out = cut(&file, "files", (first + 300, last - 1), Damage::Cells);
    let reported = ended(first, last, left_out - 1);
    let big = big.to_str().unwrap();
    corrupt(&run(&env, &id, &["by-type", big]), &reported);
    corrupt(
        &run(&env, &id, &["top", "--files", "--type", "file", big]),
        &reported,
    );
}

/// `by-type` of a directory and `top --files --type file` of it, whose
/// reads of `files` give a row whose damaged key reads below the
/// directory's id, in place of its own, fail `index_corrupt` where they
/// counted that row among the directory's files.
#[test]
fn p5_core_31_by_type_and_a_count_of_a_read_given_a_key_below_it_fail() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let big = root.join("big");
    let big = big.to_str().unwrap();
    let (first, last) = ids_of(&file, "big");
    cut(&file, "files", (first + 300, last - 1), Damage::Below);
    let reported = format!(
        "the rows of dirs and files from id {first} to {last} are not each id once: a read of \
         them gave {} rows of ids 1 to {last} ",
        last - first + 1
    );
    corrupt(&run(&env, &id, &["by-type", big]), &reported);
    corrupt(
        &run(&env, &id, &["top", "--files", "--type", "file", big]),
        &reported,
    );
}

/// The MCP server's `duscope_by_type` runs the same read: of the damaged
/// directory, it fails `index_corrupt`.
#[test]
fn p5_core_31_the_by_type_tool_of_a_directory_cut_short_fails() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let (first, last) = ids_of(&file, "big");
    let left_out = cut(&file, "files", (first + 300, last - 1), Damage::Cells);
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            },
            "name": "duscope_by_type",
            "arguments": {"scan_id": id, "path": root.join("big")},
        },
    });
    let mut child = env
        .cmd()
        .args(["mcp", "--roots", root.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{request}").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let response: Value = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|message| message["id"] == 1)
        .unwrap_or_else(|| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    let result = &response["result"];
    assert_eq!(result["isError"], true, "{response}");
    let error = &result["structuredContent"]["error"];
    assert_eq!(error["code"], "index_corrupt", "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains(&ended(first, last, left_out - 1)),
        "{error}"
    );
}

/// An export of a directory whose read of `shared_members` a damaged key
/// ends early fails `index_corrupt`, where ncdu's wrote the files after it
/// without their inode and link count; whole, it writes every file's.
#[test]
fn p5_core_31_an_export_whose_links_are_cut_short_fails() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let linked = root.join("linked");
    let linked = linked.to_str().unwrap();
    let export = |env: &TestEnv| {
        env.cmd()
            .args(["export", linked, "--scan", &id, "--format", "ncdu"])
            .output()
            .unwrap()
    };
    let out = export(&env);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ncdu = String::from_utf8(out.stdout).unwrap();
    assert_eq!(ncdu.matches("\"hlnkc\":true").count(), 1_400);
    let (first, last) = ids_of(&file, "linked");
    cut(
        &file,
        "shared_members",
        (first + 300, last - 10),
        Damage::Key,
    );
    let out = export(&env);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(5), "{stderr}");
    assert!(
        stderr.contains("but shared_members and hardlinks give it no inode"),
        "{stderr}"
    );
}

/// `clean`'s plan of a directory whose rows' tally a damaged page ends
/// early, and of one whose read of its members a damaged key ends early,
/// fails `index_corrupt`; whole, each is a dry run's plan.
#[test]
fn p5_core_31_a_clean_plan_cut_short_fails() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let (big, a) = (root.join("big"), root.join("linked/a"));
    let (big, a) = (big.to_str().unwrap(), a.to_str().unwrap());
    for item in [big, a] {
        let plan = answered(&run(&env, &id, &["clean", item]), 1);
        assert_eq!(plan["error"]["code"], "confirmation_required", "{plan}");
    }
    let copy = env.tmp_dir().join("whole.db");
    fs::copy(&file, &copy).unwrap();
    let (first, last) = ids_of(&file, "big");
    let left_out = cut(&file, "files", (first + 300, last - 1), Damage::Cells);
    corrupt(
        &run(&env, &id, &["clean", big]),
        &format!("no row of dirs or files has id {left_out},"),
    );
    fs::copy(&copy, &file).unwrap();
    let (first, last) = ids_of(&file, "linked/a");
    cut(&file, "shared_members", (first, last - 10), Damage::Key);
    corrupt(&run(&env, &id, &["clean", a]), "shared_members");
}

/// The count, least id, greatest id and sum of the ids of `dirs` and
/// `files` from `first` to `last` in the saved scan `file`.
fn figures(file: &Path, first: u32, last: u32) -> (i64, i64, i64, i64) {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    db.query_row(
        "SELECT COUNT(*), MIN(id), MAX(id), SUM(id) FROM (SELECT id FROM dirs \
         WHERE id BETWEEN ?1 AND ?2 UNION ALL SELECT id FROM files WHERE id BETWEEN ?1 AND ?2)",
        [first, last],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
    .unwrap()
}

/// `clean`'s plan and `export` of a directory whose ids repeat in pairs
/// that balance fail `index_corrupt` (exit 5), where a read held by the
/// count, least id, greatest id and sum of its ids alone takes the
/// directory's rows as whole: two files moved onto the ids of two of its
/// subdirectories, one up and one down by one, so that each of those ids
/// comes twice, the two left out are missing, and the four figures are
/// those of each id once. Whole, the plan is a dry run's and the export
/// writes. The two subdirectories lie past the first 256 ids, the block of
/// rows the reader loads to find `big`, so that its read of the range
/// meets the damage first.
#[test]
fn p5_core_31_a_clean_plan_and_an_export_of_ids_that_repeat_in_pairs_that_balance_fail() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for d in 0..20 {
        let dir = root.join(format!("big/d{d:02}"));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..30 {
            fs::write(dir.join(format!("f{f:02}.txt")), vec![b'x'; f % 7 + 1]).unwrap();
        }
    }
    let id = save(&env, &root);
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    let big = root.join("big");
    let big = big.to_str().unwrap();
    let export = |env: &TestEnv| {
        env.cmd()
            .args(["export", big, "--scan", &id, "--format", "ndjson"])
            .output()
            .unwrap()
    };
    let plan = answered(&run(&env, &id, &["clean", big]), 1);
    assert_eq!(plan["error"]["code"], "confirmation_required", "{plan}");
    let out = export(&env);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (first, last) = ids_of(&file, "big");
    let (low, _) = ids_of(&file, "big/d10");
    let (high, _) = ids_of(&file, "big/d15");
    assert!(256 <= low && low + 1 < high - 1, "{low}, {high}");
    let whole = figures(&file, first, last);
    let db = Connection::open(&file).unwrap();
    let parents: (u32, u32) = db
        .query_row(
            "SELECT (SELECT parent_id FROM files WHERE id = ?1), \
             (SELECT parent_id FROM files WHERE id = ?2)",
            [low + 1, high - 1],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(parents, (low, ids_of(&file, "big/d14").0));
    db.execute_batch(&format!(
        "UPDATE files SET id = {low} WHERE id = {}; UPDATE files SET id = {high} WHERE id = {};",
        low + 1,
        high - 1
    ))
    .unwrap();
    drop(db);
    assert_eq!(figures(&file, first, last), whole);
    refused(&run(&env, &id, &["clean", big]));
    let out = export(&env);
    assert_eq!(
        out.status.code(),
        Some(5),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let error: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(error["error"]["code"], "index_corrupt", "{error}");
}

/// A scan of a single file, stored as its root with no directory row,
/// answers `by-type` and `top --files --type file` with its one file.
#[test]
fn p5_core_31_a_scan_of_a_single_file_counts_it() {
    let env = TestEnv::new();
    let one = fs::canonicalize(env.tmp_dir()).unwrap().join("one.txt");
    fs::write(&one, b"twelve bytes").unwrap();
    let id = save(&env, &one);
    let one = one.to_str().unwrap();
    let by_type = answered(&run(&env, &id, &["by-type", one]), 0);
    assert_eq!(classes(&by_type), [("docs".to_owned(), 1)], "{by_type}");
    let top = answered(
        &run(&env, &id, &["top", "--files", "--type", "file", one]),
        0,
    );
    assert_eq!(top["total_count"], 1, "{top}");
}

/// `by-type`, `top --files --type file` and `clean`'s plan of a directory
/// whose `last_id` a damaged row ends before its last subdirectory fail
/// `index_corrupt` at the row after it, which lies in the directory, where
/// each answered from the subtree's rows before it.
#[test]
fn p5_core_31_a_directory_whose_last_id_ends_early_fails() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let linked = root.join("linked");
    let linked = linked.to_str().unwrap();
    let verbs: [&[&str]; 3] = [
        &["by-type", linked],
        &["top", "--files", "--type", "file", linked],
        &["clean", linked],
    ];
    for (args, exit) in verbs.iter().zip([0, 0, 1]) {
        answered(&run(&env, &id, args), exit);
    }
    let (first, _) = ids_of(&file, "linked");
    let (_, a_last) = ids_of(&file, "linked/a");
    let (b, _) = ids_of(&file, "linked/b");
    assert_eq!(b, a_last + 1);
    let db = Connection::open(&file).unwrap();
    let changed = db
        .execute(
            "UPDATE dirs SET last_id = ?1 WHERE id = ?2",
            rusqlite::params![a_last, first],
        )
        .unwrap();
    assert_eq!(changed, 1);
    drop(db);
    let reported = format!(
        "dirs row {b}: it follows the last_id {a_last} of entry {first}, but its parent_id \
         {first} is no directory above that entry"
    );
    for args in verbs {
        corrupt(&run(&env, &id, args), &reported);
    }
}

/// A saved scan of `big/`, six folders of 30 files, all of whose rows lie in
/// the first 256 ids, which the reader loads together.
/// The tree's root, the scan's id and its file.
fn one_block(env: &TestEnv) -> (PathBuf, String, PathBuf) {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for d in 0..6 {
        let dir = root.join(format!("big/d{d}"));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..30 {
            fs::write(dir.join(format!("f{f:02}.bin")), vec![b'x'; 5_000]).unwrap();
        }
    }
    let id = save(env, &root);
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    (root, id, file)
}

/// Damages a row of the saved scan `file` that is no item's own: the last
/// file of `big/d3` has itself for its parent.
fn damage_a_row(file: &Path) {
    let (_, last) = ids_of(file, "big/d3");
    assert!(last < 256, "{last}");
    let db = Connection::open(file).unwrap();
    let rows = db
        .execute("UPDATE files SET parent_id = id WHERE id = ?1", [last])
        .unwrap();
    assert_eq!(rows, 1);
}

/// Every file of [`one_block`]'s tree is where it was.
fn all_there(root: &Path) {
    for d in 0..6 {
        let dir = root.join(format!("big/d{d}"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 30, "{}", dir.display());
    }
}

/// `clean` refuses a plan when what it reads of the saved scan is damaged:
/// `index_corrupt` (exit 5), with and without `--yes`, by either method, and
/// nothing moves.
#[test]
fn p5_core_28b_clean_refuses_a_plan_of_a_damaged_scan() {
    let env = TestEnv::new();
    let (root, id, file) = one_block(&env);
    let (big, one) = (root.join("big"), root.join("big/d0/f00.bin"));
    let items = [big.to_str().unwrap(), one.to_str().unwrap()];
    for item in items {
        let plan = answered(&run(&env, &id, &["clean", item]), 1);
        assert_eq!(plan["error"]["code"], "confirmation_required", "{plan}");
    }
    damage_a_row(&file);
    for item in items {
        for flags in [
            &[][..],
            &["--permanent"],
            &["--yes"],
            &["--yes", "--permanent"],
        ] {
            let args = [&["clean", item], flags].concat();
            corrupt(&run(&env, &id, &args), "parent_id");
            all_there(&root);
        }
    }
}

/// So does `duscope_delete`, in a dry run and in one that acts.
#[test]
fn p5_core_28b_the_delete_tool_refuses_a_plan_of_a_damaged_scan() {
    let env = TestEnv::new();
    let (root, id, file) = one_block(&env);
    let one = root.join("big/d0/f00.bin");
    let facts = answered(&run(&env, &id, &["explain", one.to_str().unwrap()]), 0);
    let item = json!({
        "path": one,
        "handle": facts["result"]["handle"],
        "expect_bytes": facts["result"]["freeable_now_bytes"],
    });
    let plan = tool(&env, &root, "duscope_delete", &json!({"items": [&item]}));
    assert_eq!(plan["ok"], true, "{plan}");
    damage_a_row(&file);
    for dry_run in [true, false] {
        let plan = tool(
            &env,
            &root,
            "duscope_delete",
            &json!({"items": [&item], "dry_run": dry_run}),
        );
        assert_eq!(plan["error"]["code"], "index_corrupt", "{plan}");
        all_there(&root);
    }
}

/// Sets `column` of one row of `table` of the saved scan `file` to `value`:
/// the row whose name is `name`.
fn set(file: &Path, table: &str, name: &str, column: &str, value: impl rusqlite::ToSql) {
    let db = Connection::open(file).unwrap();
    let rows = db
        .execute(
            &format!("UPDATE {table} SET {column} = ?1 WHERE name = CAST(?2 AS BLOB)"),
            rusqlite::params![value, name],
        )
        .unwrap();
    assert_eq!(rows, 1, "{table} {name} {column}");
}

/// `explain` of a folder fails `index_corrupt` (exit 5) where its row holds
/// an `errors` that is no error number, and so does `duscope_explain`, with
/// nothing but the envelope on stdout. An error's number there is a folder
/// that could not be read: both answer, with the scan's counts.
#[test]
fn p5_core_28b_explain_fails_on_an_error_that_is_no_error_number() {
    let env = TestEnv::new();
    let (root, id, file) = one_block(&env);
    let d0 = root.join("big/d0");
    let args = json!({"path": d0, "scan_id": id});
    for errors in [13, -1] {
        set(&file, "dirs", "d0", "errors", errors);
        let out = run(&env, &id, &["explain", d0.to_str().unwrap()]);
        let by_tool = tool(&env, &root, "duscope_explain", &args);
        if errors == -1 {
            corrupt(&out, "its errors -1 is no error number");
            assert_eq!(by_tool["error"]["code"], "index_corrupt", "{by_tool}");
            continue;
        }
        for facts in [answered(&out, 0), by_tool] {
            assert_eq!(facts["scan"]["file_count"], 180, "{facts}");
            assert_eq!(facts["result"]["confidence"], "low", "{facts}");
        }
    }
}

/// `explain` asks whether a read failed after its last: here the one that
/// lists the folders under the path the excludes kept the scan out of, `ex`,
/// whose row lies past the first 256 ids.
#[test]
fn p5_core_28b_explain_fails_where_its_last_read_does() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    let big = root.join("big");
    fs::create_dir_all(big.join("ex")).unwrap();
    for f in 0..300 {
        fs::write(big.join(format!("f{f:03}.bin")), b"x").unwrap();
    }
    let out = env
        .cmd()
        .args(["scan", root.to_str().unwrap(), "--save", "--json"])
        .args(["--exclude", "ex"])
        .output()
        .unwrap();
    let id = answered(&out, 0)["scan"]["id"].as_str().unwrap().to_owned();
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    assert!(ids_of(&file, "big/ex").0 > 256);
    let args = ["explain", big.to_str().unwrap()];
    let facts = answered(&run(&env, &id, &args), 0);
    let excluded = &facts["scan"]["excluded"];
    assert_eq!(excluded[0]["path"], json!(big.join("ex")), "{facts}");
    set(&file, "dirs", "ex", "name", b"a/b");
    corrupt(&run(&env, &id, &args), "its name");
}

/// `scans --check` refuses a file's row whose `charged` is neither 0 nor 1
/// and a directory's whose `errors` is no error number, and names the row.
#[test]
fn p5_core_28b_check_refuses_a_value_no_scan_writes() {
    let env = TestEnv::new();
    let (_, id, file) = one_block(&env);
    let sound = fs::read(&file).unwrap();
    let check = || {
        env.cmd()
            .args(["scans", "--check", &id, "--json"])
            .output()
            .unwrap()
    };
    let (d0, _) = ids_of(&file, "big/d0");
    set(&file, "dirs", "d0", "errors", 13);
    assert_ne!(check().status.code(), Some(5));
    for (table, row, column, value, what) in [
        ("files", d0 + 1, "charged", 2, "is neither 0 nor 1"),
        ("files", d0 + 1, "charged", -1, "is neither 0 nor 1"),
        ("dirs", d0, "errors", -1, "is no error number"),
        ("dirs", d0, "errors", 0, "is no error number"),
        ("dirs", d0, "errors", 1 << 31, "is no error number"),
    ] {
        fs::write(&file, &sound).unwrap();
        let change = format!("UPDATE {table} SET {column} = ?1 WHERE id = ?2");
        let db = Connection::open(&file).unwrap();
        assert_eq!(db.execute(&change, (value, row)).unwrap(), 1);
        drop(db);
        corrupt(
            &check(),
            &format!("{table} row {row}: its {column} {value} {what}"),
        );
    }
}

/// Damage to a saved scan that hides `big/d0/f00.bin` from a lookup by name.
#[derive(Debug, Clone, Copy)]
enum Hidden {
    /// Zeros over the cells of `dirs_parent_name`, its one page's header
    /// left whole.
    Zeroed,
    /// `big` is its own parent.
    OwnParent,
    /// One bit of the file's name, in its row.
    Bit,
}

const HIDDEN: [Hidden; 3] = [Hidden::Zeroed, Hidden::OwnParent, Hidden::Bit];

/// Damages the saved scan `file` of [`one_block`]'s tree so.
fn hide(file: &Path, how: Hidden) {
    let db = Connection::open(file).unwrap();
    let change = match how {
        Hidden::OwnParent => "UPDATE dirs SET parent_id = id WHERE name = CAST('big' AS BLOB)",
        // `n` and `o` differ in their last bit.
        Hidden::Bit => {
            "UPDATE files SET name = CAST('f00.bio' AS BLOB) WHERE name = CAST('f00.bin' AS BLOB) \
             AND parent_id = (SELECT id FROM dirs WHERE name = CAST('d0' AS BLOB))"
        }
        Hidden::Zeroed => {
            let (size, page): (i64, i64) = db
                .query_row(
                    "SELECT (SELECT page_size FROM pragma_page_size), rootpage FROM \
                     sqlite_schema WHERE name = 'dirs_parent_name'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            drop(db);
            let size = usize::try_from(size).unwrap();
            let at = (usize::try_from(page).unwrap() - 1) * size;
            let mut bytes = fs::read(file).unwrap();
            assert_eq!(bytes[at], 0x0a, "a leaf of an index");
            let content = usize::from(u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]));
            bytes[at + content..at + size].fill(0);
            fs::write(file, bytes).unwrap();
            return;
        }
    };
    assert_eq!(db.execute(change, []).unwrap(), 1, "{how:?}");
}

/// Writes other bytes over `file`, as many as it held.
fn rewritten(file: &Path) {
    let size = usize::try_from(fs::metadata(file).unwrap().len()).unwrap();
    fs::write(file, vec![b'y'; size]).unwrap();
}

/// The facts of `path` in the saved scan `id`, which its handle names.
fn facts(env: &TestEnv, id: &str, path: &Path) -> Value {
    let out = run(env, id, &["explain", path.to_str().unwrap()]);
    answered(&out, 0)["result"].clone()
}

/// A handle read from a saved scan names an entry the scan holds: where the
/// lookup that found it for `explain` finds nothing for `clean`, the scan is
/// damaged, and the plan fails `index_corrupt`. A file rewritten since stays,
/// as it does where the scan is whole (`path_changed`), by either method.
#[test]
fn p5_core_28b_a_handle_whose_row_a_damaged_scan_hides_deletes_nothing() {
    for permanent in [&[][..], &["--permanent"]] {
        for how in [None].into_iter().chain(HIDDEN.map(Some)) {
            let env = TestEnv::new();
            let (root, id, file) = one_block(&env);
            let one = root.join("big/d0/f00.bin");
            let handle = facts(&env, &id, &one)["handle"].clone();
            rewritten(&one);
            if let Some(how) = how {
                hide(&file, how);
            }
            let args = [
                &["clean", "--yes", "--from", handle.as_str().unwrap()],
                permanent,
            ];
            let out = run(&env, &id, &args.concat());
            match how {
                // The file's name alone is wrong, and nothing else in the
                // scan: the message names the file.
                Some(Hidden::Bit) => corrupt(&out, "big/d0/f00.bin"),
                Some(_) => drop(refused(&out)),
                None => {
                    let error = answered(&out, 1)["error"]["code"].clone();
                    assert_eq!(error, "path_changed");
                }
            }
            all_there(&root);
        }
    }
}

/// Nor does an item named by its path, where the damage shows in the folder
/// that lists it.
#[test]
fn p5_core_28b_a_path_whose_row_a_damaged_scan_hides_deletes_nothing() {
    for how in [Hidden::Zeroed, Hidden::OwnParent] {
        let env = TestEnv::new();
        let (root, id, file) = one_block(&env);
        // A file, and a folder, made since the scan: no damage.
        for (new, folder) in [("big/d0/new.bin", false), ("big/d0/new", true)] {
            let new = root.join(new);
            if folder {
                fs::create_dir(&new).unwrap();
            } else {
                fs::write(&new, b"new").unwrap();
            }
            let args = ["clean", "--yes", "--permanent", new.to_str().unwrap()];
            answered(&run(&env, &id, &args), 0);
            assert!(!new.exists());
        }
        hide(&file, how);
        for item in ["big/d0/f00.bin", "big/d0", "big"] {
            let item = root.join(item);
            for flags in [&["--yes"][..], &["--yes", "--permanent"]] {
                let args = [&["clean", item.to_str().unwrap()], flags].concat();
                refused(&run(&env, &id, &args));
                all_there(&root);
            }
        }
    }
}

/// So does `duscope_delete`.
#[test]
fn p5_core_28b_the_delete_tool_deletes_nothing_by_a_handle_a_damaged_scan_hides() {
    for how in HIDDEN {
        let env = TestEnv::new();
        let (root, id, file) = one_block(&env);
        let one = root.join("big/d0/f00.bin");
        let facts = facts(&env, &id, &one);
        let item = json!({
            "path": one,
            "handle": facts["handle"],
            "expect_bytes": facts["freeable_now_bytes"],
        });
        rewritten(&one);
        hide(&file, how);
        for dry_run in [true, false] {
            let plan = tool(
                &env,
                &root,
                "duscope_delete",
                &json!({"items": [&item], "dry_run": dry_run}),
            );
            assert_eq!(plan["error"]["code"], "index_corrupt", "{how:?}: {plan}");
            all_there(&root);
        }
    }
}

/// A handle for an entry no saved scan holds names no scan: the plan
/// measures the entry, and beside a handle the scan gave, acts on both.
#[test]
fn p5_core_28b_a_handle_that_names_no_scan_plans_as_before() {
    let env = TestEnv::new();
    let (root, id, _) = one_block(&env);
    let (one, new) = (root.join("big/d0/f00.bin"), root.join("new.bin"));
    fs::write(&new, vec![b'n'; 5_000]).unwrap();
    let out = env
        .cmd()
        .args(["explain", new.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let unscanned = answered(&out, 0);
    assert_eq!(unscanned["scan"], Value::Null, "{unscanned}");
    let scanned = facts(&env, &id, &one);
    let handles = [&unscanned["result"]["handle"], &scanned["handle"]].map(|h| h.as_str().unwrap());
    let args = [
        "clean",
        "--yes",
        "--permanent",
        "--from",
        handles[0],
        "--from",
        handles[1],
    ];
    let done = answered(&run(&env, &id, &args), 0);
    assert_eq!(done["result"]["deleted_count"], 2, "{done}");
    assert!(!new.exists() && !one.exists());
}

/// The envelope of a call of the tool `name` with `arguments`, to a server
/// whose input stays open until it has answered: a client gone stops a
/// delete's plan.
fn tool(env: &TestEnv, root: &Path, name: &str, arguments: &Value) -> Value {
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            },
            "name": name,
            "arguments": arguments,
        },
    });
    let mut child = env
        .cmd()
        .args(["mcp", "--roots", root.to_str().unwrap(), "--allow-delete"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{request}").unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let answer = loop {
        let line = lines.next().expect("an answer").unwrap();
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["id"] == 1 {
            break message;
        }
    };
    drop(stdin);
    child.wait().unwrap();
    answer["result"]["structuredContent"].clone()
}
