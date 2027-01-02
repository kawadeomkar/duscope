//! P5-REPO-02C: saved scans under the test clock, which stands still
//! (`DUSCOPE_TEST_NOW`, in the debug build the tests run). Each scan starts
//! after the ones saved before it, so `latest` is the last one saved, and
//! its id takes no random byte, so a test that saves the same scans of the
//! same root in the same order meets the same ids on every run. `--test-now`
//! and an import's file still give a scan its time to the nanosecond.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use duscope_core::query::timegrammar;
use duscope_testkit::TestEnv;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
}

/// `duscope ARGS --json --index-dir DIR`: its envelope.
fn json(env: &TestEnv, dir: &Path, args: &[&str]) -> Value {
    let out = env
        .cmd()
        .args(args)
        .arg("--json")
        .arg("--index-dir")
        .arg(dir)
        .output()
        .unwrap();
    ok(&out)
}

/// The id of the scan an envelope names.
fn id(envelope: &Value) -> String {
    envelope["scan"]["id"].as_str().unwrap().to_owned()
}

/// A small tree to scan, its path canonical.
fn tree(env: &TestEnv) -> String {
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("a.bin"), vec![1; 8192]).unwrap();
    fs::write(root.join("sub/b.bin"), vec![2; 4096]).unwrap();
    root.to_str().unwrap().to_owned()
}

/// An index directory of the test's own.
fn index(env: &TestEnv, name: &str) -> PathBuf {
    env.tmp_dir().join(name)
}

fn file(dir: &Path, id: &str) -> PathBuf {
    dir.join("scans").join(format!("{id}.db"))
}

/// The start the saved scan `id` records, Unix nanoseconds.
fn started(dir: &Path, id: &str) -> i64 {
    Connection::open_with_flags(file(dir, id), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row(
            "SELECT value FROM scan_meta WHERE key = 'started_at'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

/// The saved scans `scans` lists, newest first.
fn listed(env: &TestEnv, dir: &Path) -> Vec<String> {
    json(env, dir, &["scans"])["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|scan| scan["id"].as_str().unwrap().to_owned())
        .collect()
}

/// `latest` after each of six scans of one root is the scan just saved, and
/// `scans` lists them in the order they were saved, newest first. It is so
/// too once the older ones are removed, when fewer scans are left than were
/// saved before, and beside a saved scan that cannot be read.
#[test]
fn p5_repo_02c_latest_is_the_last_saved_scan() {
    let env = TestEnv::new();
    let root = tree(&env);
    let dir = index(&env, "latest");
    let mut saved: Vec<String> = Vec::new();
    let save = |saved: &mut Vec<String>| {
        saved.push(id(&json(&env, &dir, &["scan", &root, "--save"])));
        let latest = id(&json(&env, &dir, &["top", &root, "--no-scan"]));
        assert_eq!(&latest, saved.last().unwrap(), "{saved:?}");
        let newest_first: Vec<String> = saved.iter().rev().cloned().collect();
        assert_eq!(listed(&env, &dir), newest_first);
    };
    for _ in 0..6 {
        save(&mut saved);
    }
    for gone in saved.drain(..4) {
        fs::remove_file(file(&dir, &gone)).unwrap();
    }
    for _ in 0..3 {
        save(&mut saved);
    }
    fs::write(file(&dir, "000000000000"), b"not an index").unwrap();
    let last = id(&json(&env, &dir, &["scan", &root, "--save"]));
    assert_eq!(id(&json(&env, &dir, &["top", &root, "--no-scan"])), last);
}

/// A scan saved with the test clock set an hour later starts at that instant
/// itself: the scans saved at another one do not move it on.
#[test]
fn p5_repo_02c_a_scan_at_another_instant_starts_at_it() {
    let env = TestEnv::new();
    let root = tree(&env);
    let dir = index(&env, "later");
    let save = ["scan", &root, "--save"];
    json(&env, &dir, &save);
    json(&env, &dir, &save);
    let hour = 3_600_000_000_000;
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    let out = env
        .cmd()
        .env("DUSCOPE_TEST_NOW", timegrammar::iso8601(now + hour))
        .args(save)
        .arg("--json")
        .arg("--index-dir")
        .arg(&dir)
        .output()
        .unwrap();
    assert_eq!(started(&dir, &id(&ok(&out))), now + hour);
}

/// The same scans saved in the same order have the same ids and starts in
/// every index directory, whichever verb saves them, and no two share an id.
#[test]
fn p5_repo_02c_the_same_saves_give_the_same_ids() {
    let env = TestEnv::new();
    let root = tree(&env);
    let under = format!("{root}/sub");
    let runs: Vec<Vec<(String, i64)>> = ["one", "two"]
        .iter()
        .map(|name| {
            let dir = index(&env, name);
            let mut ids = Vec::new();
            for args in [
                &["top", &root][..],
                &["scan", &root, "--save"],
                &["rescan", &root, "--full"],
                &["scan", &under, "--save"],
                &["rescan", &root],
                &["scan", &root, "--save"],
            ] {
                ids.push(id(&json(&env, &dir, args)));
            }
            // The id the output gave is the id of the scan saved.
            ids.into_iter()
                .map(|id| {
                    let at = started(&dir, &id);
                    (id, at)
                })
                .collect()
        })
        .collect();
    assert_eq!(runs[0], runs[1]);
    let ids: BTreeSet<&str> = runs[0].iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids.len(), 6, "{runs:?}");
    // The first at the clock's own instant, and each a nanosecond on.
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    let starts: Vec<i64> = runs[0].iter().map(|(_, at)| *at).collect();
    assert_eq!(starts, (now..now + 6).collect::<Vec<i64>>());
}

/// A scan whose time is given keeps it to the nanosecond, whatever is saved
/// beside it: `--test-now`'s instant, here the clock's own, and the time an
/// import's file records, the clock's too. Their ids still differ.
#[test]
fn p5_repo_02c_a_time_that_is_given_is_kept() {
    let env = TestEnv::new();
    let root = tree(&env);
    let dir = index(&env, "given");
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    let mut ids = BTreeSet::new();
    for _ in 0..3 {
        let given = ["scan", &root, "--save", "--test-now", env.test_now()];
        ids.insert(id(&json(&env, &dir, &given)));
    }
    let export = env.tmp_dir().join("tree.ncdu");
    fs::write(
        &export,
        format!(
            r#"[1,2,{{"progname":"ncdu","timestamp":{}}},[{{"name":"/t","asize":0,"dsize":0}},{{"name":"a","asize":1,"dsize":4096}}]]"#,
            now / 1_000_000_000
        ),
    )
    .unwrap();
    for _ in 0..2 {
        let import = ["import", export.to_str().unwrap()];
        ids.insert(id(&json(&env, &dir, &import)));
    }
    assert_eq!(ids.len(), 5, "{ids:?}");
    for id in &ids {
        assert_eq!(started(&dir, id), now, "{id}");
    }
}

/// A scan whose id, in its output already, names a file by the time of its
/// save is saved under a fresh id, which is no random one either: the same
/// in every index directory. The output is longer than a pipe holds, so the
/// save waits for it to be read, and the file is there before the save.
#[test]
fn p5_repo_02c_the_fresh_id_of_a_taken_one_is_the_same_too() {
    let env = TestEnv::new();
    let root = tree(&env);
    // The 25 folders listed each hold their name twice, in the name and in the
    // path, by escapes of six characters a byte.
    for n in 10..35 {
        let folder = Path::new(&root).join(format!("{n}{}", "\u{1}".repeat(250)));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.bin"), vec![1; 16384]).unwrap();
    }
    let fresh = ["one", "two"].map(|name| {
        let dir = index(&env, name);
        let mut child = env
            .cmd()
            .args(["scan", &root, "--save", "--json", "--max-chars", "1000000"])
            .arg("--index-dir")
            .arg(&dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut head = Vec::new();
        (&mut stdout).take(4096).read_to_end(&mut head).unwrap();
        let text = String::from_utf8_lossy(&head);
        let (_, after) = text
            .split_once("\"id\":\"")
            .unwrap_or_else(|| panic!("no id in {text}"));
        let taken = after[..12].to_owned();
        fs::create_dir_all(dir.join("scans")).unwrap();
        fs::write(file(&dir, &taken), b"taken").unwrap();
        let mut rest = Vec::new();
        stdout.read_to_end(&mut rest).unwrap();
        assert!(rest.len() > 64 << 10, "{} bytes after {text}", rest.len());
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{stderr}");
        assert!(
            stderr.contains(&format!("scan id {taken}, which the output gives")),
            "{stderr}"
        );
        assert_eq!(fs::read(file(&dir, &taken)).unwrap(), b"taken");
        let scans = listed(&env, &dir);
        assert_eq!(scans.len(), 1, "{scans:?}");
        scans[0].clone()
    });
    assert_eq!(fresh[0], fresh[1]);
}
