//! P1-WALK-07: what a scan reports of clones: `clones_unavailable` when
//! `--clones` is asked of a filesystem without clone ids. P5-SEC-07: what
//! `explain --clones` reads of a saved scan's names.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;

use assert_cmd::Command;
use duscope_testkit::TestEnv;

fn codes(env: &TestEnv, args: &[&str]) -> Vec<String> {
    let out = Command::from_std(env.cmd())
        .args(args)
        .arg("--json")
        .arg(env.fixtures().case_root("empty"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    envelope["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn p1_walk_07_clones_asked_of_a_filesystem_without_clone_ids_warn() {
    let env = TestEnv::new();
    let warned = |args: &[&str]| codes(&env, args).iter().any(|c| c == "clones_unavailable");
    // Clones are counted by default: the default never warns.
    assert!(!warned(&["scan"]));
    assert!(!warned(&["top"]));
    assert!(!warned(&["scan", "--clones", "--no-clones"]));
    // Asked for: only APFS has clone ids. The fixture tree lies on the
    // checkout's volume, APFS on macOS and ext4 or similar on Linux.
    let apfs = cfg!(target_os = "macos");
    assert_eq!(warned(&["scan", "--clones"]), !apfs);
    assert_eq!(warned(&["top", "--clones"]), !apfs);
}

#[test]
fn p5_sec_07_explain_clones_refuses_a_files_name_past_1_kib() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("names");
    let dir = root.join("dir");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a"), b"a").unwrap();
    // A scan without clone ids, as a Linux scan is: `--clones` reads the
    // files under the directory.
    let out = env
        .cmd()
        .args(["scan", "--save", "--no-clones", "--json"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let saved: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = saved["scan"]["id"].as_str().unwrap();
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    for (len, refused) in [(1024, false), (1025, true)] {
        // The file's name in the saved scan, `len` bytes long.
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute(
                "UPDATE files SET name = ?1 WHERE kind = 'file'",
                [vec![b'n'; len]],
            )
            .unwrap();
        // The scan named: the saved scan's reader refuses the name as it
        // looks the directory up, and the latest is never a scan the reader
        // refused.
        let out = env
            .cmd()
            .args(["explain", "--clones", "--json", "--scan", id])
            .arg(&dir)
            .output()
            .unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        if refused {
            assert_eq!(out.status.code(), Some(5), "{reply:#}");
            assert_eq!(reply["error"]["code"], "index_corrupt", "{reply:#}");
            // Refused by the reader or by the read of the files under the
            // directory, whichever reads the name first.
            let message = reply["error"]["message"].as_str().unwrap();
            assert!(
                message.contains("files row ")
                    && (message.contains("its name takes 1025 bytes")
                        || message.contains("a name of 1025 bytes")),
                "{message}"
            );
        } else {
            assert!(out.status.success(), "{reply:#}");
            // Read: macOS reads no extent map; on Linux a name past 255
            // bytes is no file there, so it could not be read.
            let last = reply["result"]["evidence"]
                .as_array()
                .unwrap()
                .last()
                .unwrap();
            let last = last.as_str().unwrap();
            assert!(
                last.contains("reads no extent map") || last.ends_with("; 1 could not be read"),
                "{last}"
            );
        }
    }
}
