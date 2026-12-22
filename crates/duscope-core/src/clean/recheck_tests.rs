//! P5-CORE-19: a plan answered is made again before it acts. What its items
//! free now is held to what they freed when shown, or to `--expect-bytes`,
//! within 1%; an item gone or replaced since fails on its own. These tests
//! delete only the test's own files (`--permanent`): nothing here moves
//! anything to a Trash.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::{Attrs, WalkOptions, walk};

use super::{CleanItem, Drift, Method, clean_execute, clean_plan, clean_recheck_until};
use crate::arena::Arena;
use crate::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use crate::query::ExplainQuery;
use crate::rollup::roll_up;
use crate::rules::Caches;

/// Folders `names` under a tree in `env`'s scratch directory, each holding
/// `a.bin` of `bytes` bytes, and the tree's saved scan.
fn saved(env: &TestEnv, names: &[&str], bytes: usize) -> (PathBuf, Index) {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for name in names {
        fs::create_dir_all(root.join(name)).unwrap();
        fs::write(root.join(name).join("a.bin"), vec![1u8; bytes]).unwrap();
    }
    let mut arena = Arena::new(Attrs::Basic);
    walk(&root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let text = root.as_os_str().as_encoded_bytes().to_vec();
    let meta = ScanMeta {
        scan_id: ScanId::new(b"recheck", 1, [0; 8]),
        root: text.clone(),
        root_as_given: text,
        started_at: 1,
        finished_at: 2,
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
    let dir = env.tmp_dir().join("index");
    fs::create_dir_all(&dir).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &meta.scan_id)).unwrap();
    (root, index)
}

fn items(paths: &[PathBuf]) -> Vec<CleanItem> {
    paths
        .iter()
        .map(|path| CleanItem {
            path: path.clone(),
            handle: None,
        })
        .collect()
}

fn no_env(_: &str) -> Option<OsString> {
    None
}

/// Bytes on disk of `path` itself.
fn blocks(path: &Path) -> u64 {
    fs::symlink_metadata(path).unwrap().blocks() * 512
}

#[test]
fn p5_core_19_a_plan_made_again_is_held_to_what_it_showed() {
    let env = TestEnv::new();
    let (root, index) = saved(&env, &["dl", "big"], 20_000);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let stop = std::sync::Arc::default();
    let dl = items(&[root.join("dl")]);
    let shown = clean_plan(&dl, &index, &q, Method::Permanent).unwrap();
    let then = shown.plan.total_frees_bytes;
    // Unchanged: the same figures, and nothing to hold against them.
    let now = clean_recheck_until(&shown, &dl, &index, &q, &stop).unwrap();
    assert_eq!(now, shown);
    assert_eq!(shown.drift(&now, None), None);
    assert_eq!(shown.drift(&now, Some(then)), None);

    // 500 kB arrive: the plan made again frees them too, past 1% of what
    // it showed and of --expect-bytes, and says which item moved.
    fs::write(root.join("dl/b.bin"), vec![2u8; 500_000]).unwrap();
    let now = clean_recheck_until(&shown, &dl, &index, &q, &stop).unwrap();
    let grown =
        blocks(&root.join("dl")) + blocks(&root.join("dl/a.bin")) + blocks(&root.join("dl/b.bin"));
    assert_eq!(now.plan.items[0].frees_bytes, Some(grown));
    assert_eq!(now.plan.total_frees_bytes, grown);
    assert_eq!(now.changed_count(), 1);
    let path = root.join("dl").to_string_lossy().into_owned();
    let drift = Drift {
        shown: then,
        now: grown,
        expected: None,
        items: vec![(path.clone(), Some(then), Some(grown))],
    };
    assert_eq!(shown.drift(&now, None), Some(drift.clone()));
    assert_eq!(
        shown.drift(&now, Some(then)),
        Some(Drift {
            expected: Some(then),
            ..drift.clone()
        })
    );
    // --expect-bytes the figure now, which the person typed: it holds.
    assert_eq!(shown.drift(&now, Some(grown)), None);
    let size = |n: u64| format!("{n} B");
    assert_eq!(
        drift.message(&size, "deleted"),
        format!(
            "while the question waited, what the plan frees went from {then} B to {grown} B, \
             more than 1%, so nothing was deleted: {path} from {then} B to {grown} B"
        )
    );

    // Within 1%: a byte, a block, in a folder of 2 MB.
    fs::write(root.join("big/a.bin"), vec![3u8; 2_000_000]).unwrap();
    let big = items(&[root.join("big")]);
    let shown = clean_plan(&big, &index, &q, Method::Permanent).unwrap();
    fs::write(root.join("big/c.bin"), b"c").unwrap();
    let now = clean_recheck_until(&shown, &big, &index, &q, &stop).unwrap();
    assert!(now.plan.total_frees_bytes > shown.plan.total_frees_bytes);
    assert_eq!(shown.drift(&now, None), None);
    // Acting on it deletes what is there now.
    let mut now = now;
    let outcome = clean_execute(&mut now);
    assert_eq!((outcome.deleted_count, outcome.failed_count), (1, 0));
    assert!(fs::symlink_metadata(root.join("big")).is_err());
}

#[test]
fn p5_core_19_an_item_gone_or_replaced_since_the_plan_fails_alone() {
    let env = TestEnv::new();
    let (root, index) = saved(&env, &["x", "y", "z"], 9000);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let stop = std::sync::Arc::default();
    let list = items(&[root.join("x"), root.join("y"), root.join("z")]);
    let shown = clean_plan(&list, &index, &q, Method::Permanent).unwrap();
    // `x` replaced by another folder, `z` gone: each fails on its own, and
    // what `y` frees still answers the question.
    fs::rename(root.join("x"), root.join("x.old")).unwrap();
    fs::create_dir(root.join("x")).unwrap();
    fs::write(root.join("x/new.bin"), vec![4u8; 100_000]).unwrap();
    fs::remove_dir_all(root.join("z")).unwrap();
    let mut now = clean_recheck_until(&shown, &list, &index, &q, &stop).unwrap();
    let codes: Vec<Option<&str>> = now
        .plan
        .items
        .iter()
        .map(|item| item.error.as_ref().map(|e| e.code))
        .collect();
    assert_eq!(codes, [Some("path_changed"), None, Some("path_changed")]);
    assert_eq!(now.plan.items[1], shown.plan.items[1]);
    assert_eq!(shown.drift(&now, None), None);
    // With --expect-bytes, the figure was for all three.
    let all = shown.plan.total_frees_bytes;
    let drift = shown.drift(&now, Some(all)).unwrap();
    assert_eq!(drift.now, shown.plan.items[1].frees_bytes.unwrap());
    // Acting deletes `y` alone.
    let outcome = clean_execute(&mut now);
    assert_eq!((outcome.deleted_count, outcome.failed_count), (1, 2));
    let outcomes: Vec<Option<&str>> = now.plan.items.iter().map(|i| i.outcome).collect();
    assert_eq!(outcomes, [Some("failed"), Some("deleted"), Some("failed")]);
    assert!(root.join("x/new.bin").exists() && root.join("x.old/a.bin").exists());
    assert!(fs::symlink_metadata(root.join("y")).is_err());
}

#[test]
fn p5_core_19_a_figure_no_longer_known_is_a_change() {
    let env = TestEnv::new();
    let (root, index) = saved(&env, &["dl"], 9000);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let dl = items(&[root.join("dl")]);
    let shown = clean_plan(&dl, &index, &q, Method::Permanent).unwrap();
    // A folder made in it that the walk cannot read: what it frees is not
    // known now. As root, whom no mode stops, there is no such folder.
    if duscope_walk::effective_uid() == 0 {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir(root.join("dl/shut")).unwrap();
    fs::write(root.join("dl/shut/s.bin"), b"s").unwrap();
    fs::set_permissions(root.join("dl/shut"), fs::Permissions::from_mode(0o000)).unwrap();
    let now = clean_recheck_until(&shown, &dl, &index, &q, &std::sync::Arc::default());
    fs::set_permissions(root.join("dl/shut"), fs::Permissions::from_mode(0o755)).unwrap();
    let now = now.unwrap();
    assert_eq!(now.plan.items[0].frees_bytes, None);
    let drift = shown.drift(&now, None).unwrap();
    let path = root.join("dl").to_string_lossy().into_owned();
    assert_eq!(drift.items, [(path, shown.plan.items[0].frees_bytes, None)]);
    assert!(
        drift
            .message(&|n| n.to_string(), "moved")
            .ends_with(" to not known"),
        "{drift:?}"
    );
}

#[test]
fn p5_core_19_the_message_names_three_items_and_counts_the_rest() {
    let drift = Drift {
        shown: 10,
        now: 50,
        expected: Some(10),
        items: (1..=5)
            .map(|n| (format!("/t/{n}"), Some(2), Some(10)))
            .collect(),
    };
    assert_eq!(
        drift.message(&|n| format!("{n} bytes"), "moved"),
        "while the question waited, what the plan frees went from 10 bytes to 50 bytes, not \
         within 1% of --expect-bytes 10 bytes, so nothing was moved: /t/1 from 2 bytes to 10 \
         bytes; /t/2 from 2 bytes to 10 bytes; /t/3 from 2 bytes to 10 bytes; and 2 more"
    );
}
