//! P5-REPO-02B: a debug build keeps clean's act off the account's Trash
//! where a test calls it in its own process, whose environment says nothing
//! of a Trash: the test environment sets the variables of the commands it
//! builds alone.
//!
//! The act runs in a process of its own whose `HOME` is the test's, so that
//! what a broken guard let through would land in that one's Trash, where the
//! test looks for it. On Linux alone: macOS moves an item of the startup
//! volume to the account's own Trash whatever `HOME` says. What decides is
//! tested on both, in duscope-walk's `platform` module.

#![cfg(all(target_os = "linux", debug_assertions))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use duscope_core::arena::Arena;
use duscope_core::clean::{CleanItem, Method, clean_execute, clean_plan};
use duscope_core::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use duscope_core::query::ExplainQuery;
use duscope_core::rollup::roll_up;
use duscope_core::rules::Caches;
use duscope_testkit::TestEnv;
use duscope_walk::{Attrs, WalkOptions, walk};

/// What an act in a process of its own did: `outcome` as the child printed
/// it, whether the file is still in the tree, and the names in the Trash of
/// its `HOME`.
#[derive(Debug, PartialEq, Eq)]
struct Act {
    outcome: String,
    stayed: bool,
    trashed: Vec<String>,
}

/// Runs the child under a fresh test environment that names no
/// `XDG_DATA_HOME`, with `DUSCOPE_TEST_TRASH` set to `setting`, or unset.
fn act(setting: Option<&str>) -> Act {
    let env = TestEnv::new();
    let mut child = env.command(std::env::current_exe().unwrap());
    child
        .args(["--exact", "p5_repo_02b_child_moves_a_file_to_the_trash"])
        .args(["--ignored", "--nocapture"])
        .env_remove("XDG_DATA_HOME")
        .env_remove("DUSCOPE_TEST_TRASH");
    if let Some(setting) = setting {
        child.env("DUSCOPE_TEST_TRASH", setting);
    }
    let out = child.output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let outcome = stderr
        .lines()
        .find_map(|line| line.strip_prefix("outcome: "))
        .unwrap_or_else(|| panic!("the child did not run: {stderr}"));
    let files = env.home().join(".local/share/Trash/files");
    let trashed = fs::read_dir(files).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        },
    );
    Act {
        outcome: outcome.to_owned(),
        stayed: env.tmp_dir().join("tree/a.bin").exists(),
        trashed,
    }
}

#[test]
fn p5_repo_02b_an_act_in_a_tests_own_process_moves_nothing_to_the_trash() {
    for setting in [None, Some("guard")] {
        assert_eq!(
            act(setting),
            Act {
                outcome: "trashed 0, failed 1, trash_unavailable".to_owned(),
                stayed: true,
                trashed: Vec::new(),
            },
            "{setting:?}"
        );
    }
}

#[test]
fn p5_repo_02b_allow_lets_an_act_in_a_tests_own_process_reach_its_homes_trash() {
    assert_eq!(
        act(Some("allow")),
        Act {
            outcome: "trashed 1, failed 0, none".to_owned(),
            stayed: false,
            trashed: vec!["a.bin".to_owned()],
        }
    );
}

/// Plans the move of a file of its own to the Trash, from a scan it saves,
/// and carries the plan out, as the viewer does on a `yes`.
#[test]
#[ignore = "run in a child process by the tests above, whose HOME is theirs"]
fn p5_repo_02b_child_moves_a_file_to_the_trash() {
    let var = |name| PathBuf::from(std::env::var_os(name).unwrap_or_default());
    let (home, base) = (var("HOME"), var("TMPDIR"));
    // Started by hand, its HOME would be the account's.
    let theirs = home.parent().is_some_and(|root| {
        root.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("duscope-test-"))
            && base.starts_with(root)
    });
    if !theirs {
        eprintln!("skipped: HOME is not a test environment's");
        return;
    }
    let root = fs::canonicalize(&base).unwrap().join("tree");
    fs::create_dir(&root).unwrap();
    let file = root.join("a.bin");
    fs::write(&file, vec![7u8; 3000]).unwrap();
    let mut arena = Arena::new(Attrs::Basic);
    walk(&root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let started_at = i64::try_from(now.as_nanos()).unwrap();
    let text = root.as_os_str().as_encoded_bytes().to_vec();
    let meta = ScanMeta {
        scan_id: ScanId::new(b"trash", 1, [0; 8]),
        root: text.clone(),
        root_as_given: text,
        started_at,
        finished_at: started_at + 1,
        options: "{}".to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 1,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: true,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    };
    let scans = base.join("scans");
    fs::create_dir(&scans).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, &scans).unwrap();
    let index = Index::open(&index_path(&scans, &meta.scan_id)).unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &|_| None,
    };
    let item = CleanItem {
        path: file,
        handle: None,
    };
    let mut plan = clean_plan(&[item], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.plan.items[0].action, "trash", "{:?}", plan.plan);
    let outcome = clean_execute(&mut plan);
    eprintln!(
        "outcome: trashed {}, failed {}, {}",
        outcome.trashed_count,
        outcome.failed_count,
        plan.plan.items[0].error.as_ref().map_or("none", |e| e.code)
    );
}
