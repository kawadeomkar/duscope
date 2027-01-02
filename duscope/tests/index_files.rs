//! P5-CORE-30: index files, ids and the index directory, through the
//! binary. A save under a umask that clears the owner's bits leaves an
//! index directory later saves can write; an index directory whose name
//! `SQLite` would parse as a URI saves its scan there; a saved scan, or the
//! directory of saved scans, that the system will not let duscope read is
//! `permission_denied`, not a damaged file nor no scans at all; the latest
//! scan of a path says which newer scan it passed over; a file `--trust`
//! names outside an index directory is not taken for one's; and a stored
//! `kind` is one of the three the format lists.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use duscope_testkit::TestEnv;
use serde_json::Value;

/// A small tree.
fn tree(env: &TestEnv, name: &str) -> PathBuf {
    let root = env.work_dir().join(name);
    fs::create_dir_all(root.join("a")).unwrap();
    fs::write(root.join("a/file"), vec![b'x'; 50_000]).unwrap();
    fs::write(root.join("top-file"), vec![b'x'; 9_000]).unwrap();
    fs::canonicalize(root).unwrap()
}

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The one JSON value on stdout.
fn envelope(out: &Output) -> Value {
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}\nstderr: {}", stderr(out)))
}

/// The envelope of `out`, which succeeded.
fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        stderr(out)
    );
    let envelope = envelope(out);
    assert_eq!(envelope["ok"], true, "{envelope}");
    envelope
}

/// The id of the scan `out`, a `scan --save --json`, saved.
fn saved_id(out: &Output) -> String {
    ok(out)["scan"]["id"].as_str().unwrap().to_owned()
}

/// The error object of `out`, which failed with exit `code`.
fn failed(out: &Output, code: i32) -> Value {
    assert_eq!(out.status.code(), Some(code), "{}", stderr(out));
    let envelope = envelope(out);
    assert_eq!(envelope["ok"], false, "{envelope}");
    envelope["error"].clone()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// P5-CORE-30: a save under a umask that clears the owner's write or
/// search bit (0277), the read bit too (0477), or every bit (0777) makes
/// the index directory and `scans` 0700 and the file 0600 all the same, so
/// the save succeeds, and the next save, under any umask, too. Before,
/// `scans` was left 0500 (or 0200, or 0000) and every later save failed
/// "Permission denied".
#[test]
fn p5_core_30_a_save_under_a_umask_that_clears_owner_bits_leaves_the_index_writable() {
    let env = TestEnv::new();
    let root = tree(&env, "umask");
    let bin = env.cmd().get_program().to_owned();
    for umask in ["0277", "0477", "0777"] {
        let dir = env.tmp_dir().join(format!("umask-{umask}"));
        // A coverage build writes this run's profile under the umask too,
        // and a report that merges one its owner may not read crashes: it
        // goes with the test's own files, away from the others.
        let profile = env.tmp_dir().join(format!("umask-{umask}.profraw"));
        let out = env
            .command("/bin/sh")
            .env("LLVM_PROFILE_FILE", &profile)
            .arg("-c")
            .arg(format!("umask {umask} && exec \"$0\" \"$@\""))
            .arg(&bin)
            .args([
                "scan",
                root.to_str().unwrap(),
                "--save",
                "--json",
                "--index-dir",
            ])
            .arg(&dir)
            .output()
            .unwrap();
        let first = saved_id(&out);
        let file = dir.join("scans").join(format!("{first}.db"));
        assert_eq!(mode(&dir), 0o700, "umask {umask}");
        assert_eq!(mode(&dir.join("scans")), 0o700, "umask {umask}");
        assert_eq!(mode(&file), 0o600, "umask {umask}");
        let index_dir = dir.to_str().unwrap();
        let second = saved_id(&run(
            &env,
            &[
                "scan",
                root.to_str().unwrap(),
                "--save",
                "--json",
                "--index-dir",
                index_dir,
            ],
        ));
        for id in [&first, &second] {
            ok(&run(
                &env,
                &["summary", "--scan", id, "--index-dir", index_dir, "--json"],
            ));
        }
    }
}

/// P5-CORE-30: a relative index directory whose name `SQLite` would read
/// as a URI (`file:cache`, `file:x?mode=memory&y=`) saves the scan in the
/// file duscope made there, whole, and reads it back: never a database
/// elsewhere, or in memory, with an empty file renamed into place.
#[test]
fn p5_core_30_an_index_directory_named_like_a_uri_saves_the_scan_there() {
    let env = TestEnv::new();
    let root = tree(&env, "uri");
    let work = env.work_dir();
    for name in ["file:cache", "file:x?mode=memory&y="] {
        let out = env
            .cmd()
            .current_dir(&work)
            .args([
                "scan",
                root.to_str().unwrap(),
                "--save",
                "--json",
                "--index-dir",
                name,
            ])
            .output()
            .unwrap();
        let id = saved_id(&out);
        let file = work.join(name).join("scans").join(format!("{id}.db"));
        assert!(fs::metadata(&file).unwrap().len() > 0, "{name}: empty");
        assert!(!work.join("cache").exists(), "{name}: saved elsewhere");
        let summary = env
            .cmd()
            .current_dir(&work)
            .args(["summary", "--scan", &id, "--index-dir", name, "--json"])
            .output()
            .unwrap();
        assert_eq!(ok(&summary)["scan"]["id"], id.as_str(), "{name}");
    }
}

/// P5-CORE-30: a saved scan duscope may not open (mode 000, or another
/// user's) is `permission_denied`, exit 4, with a hint that names the
/// file: the file may be whole, and a chmod or another user reads it.
/// Before, it was `index_corrupt`, exit 5, with the hint to scan again.
#[test]
fn p5_core_30_a_saved_scan_that_cannot_be_opened_is_permission_denied() {
    if duscope_walk::effective_uid() == 0 {
        duscope_testkit::skip("root opens a file of mode 000");
        return;
    }
    let env = TestEnv::new();
    let root = tree(&env, "closed");
    let id = saved_id(&run(
        &env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    let out = run(&env, &["top", "--scan", &id, "--json"]);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let error = failed(&out, 4);
    assert_eq!(error["code"], "permission_denied", "{error}");
    assert_eq!(error["retryable"], false, "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains(&file.display().to_string()) && message.contains("Permission denied"),
        "{message}"
    );
    let hint = error["hint"].as_str().unwrap();
    assert!(hint.starts_with("Run chmod u+r "), "{hint}");
    ok(&run(&env, &["top", "--scan", &id, "--json"]));
}

/// P5-CORE-30: a `scans` duscope may not list is `permission_denied`,
/// exit 4, naming it, for `scans` and for a scan named by its id: never
/// "0 saved scans", nor `scan_not_found` for a scan that is there.
#[test]
fn p5_core_30_saved_scans_that_cannot_be_listed_are_permission_denied() {
    if duscope_walk::effective_uid() == 0 {
        duscope_testkit::skip("root lists a directory of mode 000");
        return;
    }
    let env = TestEnv::new();
    let root = tree(&env, "unlisted");
    let id = saved_id(&run(
        &env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    let scans = env.index_dir().join("scans");
    fs::set_permissions(&scans, fs::Permissions::from_mode(0o000)).unwrap();
    let listed = run(&env, &["scans", "--json"]);
    let named = run(&env, &["top", "--scan", &id, "--json"]);
    fs::set_permissions(&scans, fs::Permissions::from_mode(0o700)).unwrap();
    for out in [&listed, &named] {
        let error = failed(out, 4);
        assert_eq!(error["code"], "permission_denied", "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.starts_with(&format!(
                "cannot list the saved scans in {}",
                scans.display()
            )),
            "{message}"
        );
        assert!(
            error["hint"]
                .as_str()
                .unwrap()
                .starts_with("Run chmod u+rwx "),
            "{error}"
        );
    }
    ok(&run(&env, &["top", "--scan", &id, "--json"]));
}

/// P5-CORE-30: where the newest saved scan of a path is damaged (cut to
/// half its length, as a copy that stopped leaves it), a verb answers from
/// the older one, as before, and stderr says which file it passed over.
#[test]
fn p5_core_30_the_latest_scan_says_which_newer_scan_it_passed_over() {
    let env = TestEnv::new();
    let root = tree(&env, "passed");
    let path = root.to_str().unwrap();
    let first = saved_id(&run(&env, &["scan", path, "--save", "--json"]));
    let second = saved_id(&run(&env, &["scan", path, "--save", "--json"]));
    assert_ne!(first, second);
    let summary = ok(&run(&env, &["summary", path, "--no-scan", "--json"]));
    let newest = summary["scan"]["id"].as_str().unwrap().to_owned();
    let other = if newest == first { &second } else { &first };
    let file = env.index_dir().join("scans").join(format!("{newest}.db"));
    let length = fs::metadata(&file).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(length / 2)
        .unwrap();
    let out = run(&env, &["summary", path, "--no-scan", "--json"]);
    assert_eq!(ok(&out)["scan"]["id"], other.as_str());
    let err = stderr(&out);
    assert!(
        err.contains(&file.display().to_string())
            && err.contains("the latest saved scan is chosen without it"),
        "{err}"
    );
}

/// P5-CORE-30: a saved scan read from a file `--trust` names outside an
/// index directory's `scans/<id>.db` layout is shown by its full id, and
/// its grandparent is taken for no index directory: no warning that it is
/// not private, no chmod for it.
#[test]
fn p5_core_30_a_trusted_file_outside_an_index_directory_is_not_taken_for_ones() {
    let env = TestEnv::new();
    let root = tree(&env, "trusted");
    let id = saved_id(&run(
        &env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    let open = env.tmp_dir().join("open");
    let elsewhere = open.join("copies");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
    let copy = elsewhere.join("honest.db");
    fs::copy(
        env.index_dir().join("scans").join(format!("{id}.db")),
        &copy,
    )
    .unwrap();
    let copy = copy.to_str().unwrap();
    let out = run(&env, &["top", "--scan", copy, "--trust", copy, "--plain"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(!err.contains("not private"), "{err}");
    assert!(!err.contains("chmod"), "{err}");
}

/// P5-CORE-30: the kinds a save stores are the three the format lists:
/// `file`, `symlink`, and `other` for a FIFO, as for a socket or a device.
#[test]
fn p5_core_30_a_save_stores_the_kinds_the_format_lists() {
    let env = TestEnv::new();
    let root = tree(&env, "kinds");
    std::os::unix::fs::symlink("top-file", root.join("link")).unwrap();
    let made = env
        .command("mkfifo")
        .arg(root.join("pipe"))
        .status()
        .unwrap();
    assert!(made.success());
    let path = root.to_str().unwrap();
    ok(&run(&env, &["scan", path, "--save", "--json"]));
    let answer = ok(&run(
        &env,
        &[
            "query",
            path,
            "--sql",
            "SELECT kind, count(*) FROM files GROUP BY kind ORDER BY kind",
            "--json",
        ],
    ));
    assert_eq!(
        answer["result"]["rows"],
        serde_json::json!([["file", 2], ["other", 1], ["symlink", 1]])
    );
}
