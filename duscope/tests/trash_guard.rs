//! P5-REPO-02B: a debug build of duscope run with nothing said about the
//! Trash, as a person runs one from a checkout, moves nothing to the home's;
//! `DUSCOPE_TEST_TRASH=allow` lets it, as a release build does.
//!
//! On Linux alone, where the home is the test's own and so is its Trash:
//! macOS moves an item of the startup volume to the account's own Trash
//! whatever `HOME` says. What decides is tested on both, in duscope-walk's
//! `platform` module.

#![cfg(all(target_os = "linux", debug_assertions))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::PathBuf;

use duscope_testkit::TestEnv;
use serde_json::Value;

/// `duscope clean FILE --yes` of a file of the test's own, with no
/// `XDG_DATA_HOME` and with `DUSCOPE_TEST_TRASH` set to `setting`, or unset:
/// its exit status and envelope, the file, and where the home's Trash would
/// hold it.
fn clean(env: &TestEnv, setting: Option<&str>) -> (Option<i32>, Value, PathBuf, PathBuf) {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir(&root).unwrap();
    let file = root.join("a.bin");
    fs::write(&file, vec![7u8; 3000]).unwrap();
    let run = |args: &[&std::ffi::OsStr]| {
        let mut cmd = env.cmd();
        cmd.args(args)
            .arg("--json")
            .env_remove("XDG_DATA_HOME")
            .env_remove("DUSCOPE_TEST_TRASH");
        if let Some(setting) = setting {
            cmd.env("DUSCOPE_TEST_TRASH", setting);
        }
        let out = cmd.output().unwrap();
        let envelope: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code(), envelope)
    };
    let (saved, envelope) = run(&["scan".as_ref(), root.as_ref(), "--save".as_ref()]);
    assert_eq!(saved, Some(0), "{envelope}");
    let (code, envelope) = run(&["clean".as_ref(), file.as_ref(), "--yes".as_ref()]);
    let trashed = env.home().join(".local/share/Trash/files/a.bin");
    (code, envelope, file, trashed)
}

#[test]
fn p5_repo_02b_a_debug_build_moves_nothing_to_the_homes_trash() {
    let env = TestEnv::new();
    let (code, envelope, file, trashed) = clean(&env, None);
    assert!(
        !trashed.exists(),
        "moved to {}: {envelope}",
        trashed.display()
    );
    assert_eq!(code, Some(1), "{envelope}");
    assert_eq!(envelope["error"]["code"], "trash_unavailable", "{envelope}");
    assert_eq!(envelope["result"]["trashed_count"], 0, "{envelope}");
    assert_eq!(fs::read(&file).unwrap(), [7u8; 3000]);
}

#[test]
fn p5_repo_02b_allow_lets_a_debug_build_move_to_the_homes_trash() {
    let env = TestEnv::new();
    let (code, envelope, file, trashed) = clean(&env, Some("allow"));
    assert_eq!(code, Some(0), "{envelope}");
    assert_eq!(envelope["result"]["trashed_count"], 1, "{envelope}");
    assert!(!file.exists(), "{envelope}");
    assert_eq!(fs::read(&trashed).unwrap(), [7u8; 3000]);
}
