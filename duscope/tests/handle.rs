//! P2-CORE-01: `explain --json` returns a handle, signed with the key it
//! makes in the index directory, that names the path as `explain` found it
//! and holds for fifteen minutes; a key others may read issues none.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Output;

use duscope_core::CoreError;
use duscope_core::handle::{Handle, KEY_FILE, Key, LIFETIME_NS};
use duscope_core::query::timegrammar;
use duscope_testkit::TestEnv;
use serde_json::Value;

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn json(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn p2_core_01_explain_hands_out_a_handle_that_verifies() {
    let env = TestEnv::new();
    let root = env.tmp_dir().join("tree");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub/big.bin"), vec![b'x'; 100_000]).unwrap();
    let root = fs::canonicalize(root).unwrap();
    let scan = json(&run(
        &env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    let file = root.join("sub/big.bin");
    // Output for people prints no handle, and makes no key.
    let out = run(&env, &["explain", file.to_str().unwrap(), "--plain"]);
    assert!(out.status.success());
    assert!(!env.index_dir().join(KEY_FILE).exists());
    let explained = json(&run(&env, &["explain", file.to_str().unwrap(), "--json"]));
    let token = explained["result"]["handle"].as_str().unwrap();
    // The key the command made, 0600, beside the indexes.
    let key_file = env.index_dir().join(KEY_FILE);
    assert_eq!(
        fs::metadata(&key_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let key = Key::from_bytes(fs::read(&key_file).unwrap().try_into().unwrap());
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    let payload = Handle::verify(&key, token, now).unwrap();
    let found = fs::symlink_metadata(&file).unwrap();
    assert_eq!(payload.path, file.as_os_str().as_bytes());
    assert_eq!((payload.dev, payload.ino), (found.dev(), found.ino()));
    assert_eq!(
        payload.allocated,
        explained["result"]["allocated_bytes"].as_u64().unwrap()
    );
    assert_eq!(payload.scan_id, scan["scan"]["id"].as_str().unwrap());
    assert_eq!(payload.expires_at, now + LIFETIME_NS);
    assert!(matches!(
        Handle::verify(&key, token, now + LIFETIME_NS + 1),
        Err(CoreError::HandleExpired)
    ));
    // A path no saved scan holds gets a handle too, with no scan.
    let elsewhere = env.tmp_dir().join("loose.txt");
    fs::write(&elsewhere, b"x").unwrap();
    let explained = json(&run(
        &env,
        &["explain", elsewhere.to_str().unwrap(), "--json"],
    ));
    let token = explained["result"]["handle"].as_str().unwrap();
    assert_eq!(Handle::verify(&key, token, now).unwrap().scan_id, "");
    // An entry changed since the scan gets none: the scan's facts are not
    // the entry's.
    let later = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_900_000_000);
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(later)
        .unwrap();
    let explained = json(&run(&env, &["explain", file.to_str().unwrap(), "--json"]));
    assert_eq!(explained["result"]["handle"], Value::Null);
    // A key others may read issues no handle; explain answers still.
    fs::set_permissions(&key_file, Permissions::from_mode(0o644)).unwrap();
    let explained = json(&run(
        &env,
        &["explain", elsewhere.to_str().unwrap(), "--json"],
    ));
    assert_eq!(explained["result"]["handle"], Value::Null);
}

/// A handle holds for fifteen minutes from when `explain` gave it, to the
/// nanosecond: 900 seconds on, it verifies, expiring then; a nanosecond
/// later, it has expired.
#[test]
fn p5_test_08b_a_handle_holds_for_fifteen_minutes_to_the_nanosecond() {
    const FIFTEEN_MINUTES: i64 = 900 * 1_000_000_000;
    let env = TestEnv::new();
    let file = env.tmp_dir().join("loose.txt");
    fs::write(&file, b"x").unwrap();
    let explained = json(&run(&env, &["explain", file.to_str().unwrap(), "--json"]));
    let token = explained["result"]["handle"].as_str().unwrap();
    let key_file = env.index_dir().join(KEY_FILE);
    let key = Key::from_bytes(fs::read(&key_file).unwrap().try_into().unwrap());
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    let payload = Handle::verify(&key, token, now + FIFTEEN_MINUTES).unwrap();
    assert_eq!(payload.expires_at, now + FIFTEEN_MINUTES);
    assert!(matches!(
        Handle::verify(&key, token, now + FIFTEEN_MINUTES + 1),
        Err(CoreError::HandleExpired)
    ));
}

/// The key is the index directory's, whichever names it (`--index-dir`,
/// `DUSCOPE_INDEX_DIR`): a handle verifies only for a `clean` that uses the
/// index directory whose key signed it.
#[test]
fn p5_sec_22b_a_handle_holds_only_in_the_index_directory_whose_key_signed_it() {
    let env = TestEnv::new();
    let root = env.tmp_dir().join("tree");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("big.bin"), vec![b'x'; 100_000]).unwrap();
    let root = fs::canonicalize(root).unwrap();
    let file = root.join("big.bin");
    let (root, file) = (root.to_str().unwrap(), file.to_str().unwrap());
    let other = env.tmp_dir().join("other-index");
    let flag = other.to_str().unwrap();
    // The environment's index directory (DUSCOPE_INDEX_DIR), and the one the
    // flag names, each with a saved scan of the tree.
    json(&run(&env, &["scan", root, "--save", "--json"]));
    json(&run(
        &env,
        &["scan", root, "--save", "--index-dir", flag, "--json"],
    ));
    let handle = |args: &[&str]| {
        let mut args = args.to_vec();
        args.extend(["explain", file, "--json"]);
        json(&run(&env, &args))["result"]["handle"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let here = handle(&[]);
    let there = handle(&["--index-dir", flag]);
    // A key in each, made by the explain that used it.
    let keys = [env.index_dir().join(KEY_FILE), other.join(KEY_FILE)];
    let [a, b] = keys.map(|key| fs::read(key).unwrap());
    assert_ne!(a, b);
    let code = |handle: &str, dir: Option<&str>| {
        let mut args = vec!["clean", "--from", handle, "--json"];
        args.extend(dir.into_iter().flat_map(|dir| ["--index-dir", dir]));
        let out = run(&env, &args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        value["error"]["code"].as_str().unwrap().to_owned()
    };
    // Each handle plans in its own index directory, and is refused in the
    // other, whose key did not sign it.
    assert_eq!(code(&here, None), "confirmation_required");
    assert_eq!(code(&here, Some(flag)), "handle_invalid");
    assert_eq!(code(&there, Some(flag)), "confirmation_required");
    assert_eq!(code(&there, None), "handle_invalid");
    assert!(Path::new(file).exists());
}

/// `file`'s modification time set to `secs` seconds and `nanos`
/// nanoseconds after the epoch, and its access time to one second before;
/// whether the filesystem kept the nanoseconds.
fn set_mtime(file: &Path, secs: u64, nanos: u32) -> bool {
    let at = std::time::UNIX_EPOCH + std::time::Duration::new(secs, nanos);
    let times = fs::FileTimes::new()
        .set_modified(at)
        .set_accessed(at - std::time::Duration::from_secs(1));
    fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_times(times)
        .unwrap();
    let kept = fs::symlink_metadata(file).unwrap();
    kept.mtime() == i64::try_from(secs).unwrap() && kept.mtime_nsec() == i64::from(nanos)
}

#[test]
fn p5_core_27_a_file_replaced_within_the_scans_second_gets_no_handle() {
    let env = TestEnv::new();
    let root = env.tmp_dir().join("tree");
    fs::create_dir_all(&root).unwrap();
    let root = fs::canonicalize(root).unwrap();
    let (kept, replaced, chmodded) = (
        root.join("kept.bin"),
        root.join("replaced.bin"),
        root.join("chmodded.bin"),
    );
    for file in [&kept, &replaced, &chmodded] {
        fs::write(file, vec![b'x'; 4096]).unwrap();
        if !set_mtime(file, 1_700_000_000, 100_000_000) {
            return duscope_testkit::skip("this filesystem keeps no sub-second modification times");
        }
    }
    json(&run(
        &env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    let handle = |file: &Path| {
        json(&run(&env, &["explain", file.to_str().unwrap(), "--json"]))["result"]["handle"].clone()
    };
    // Untouched since the scan: the scan's facts are the entry's.
    assert!(handle(&kept).is_string());
    // Replaced by another file, its modification time 0.8 s later within
    // the same second: the scan's facts are not the entry's.
    let new = root.join("new.bin");
    fs::write(&new, vec![b'y'; 1 << 20]).unwrap();
    assert!(set_mtime(&new, 1_700_000_000, 900_000_000));
    fs::rename(&new, &replaced).unwrap();
    assert_eq!(handle(&replaced), Value::Null);
    // Its mode changed since the scan, its modification time not: its
    // change time moved, which `cp -p` and `rsync -a` cannot set back.
    fs::set_permissions(&chmodded, Permissions::from_mode(0o600)).unwrap();
    assert_eq!(handle(&chmodded), Value::Null);
}
