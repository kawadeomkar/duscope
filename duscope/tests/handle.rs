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
