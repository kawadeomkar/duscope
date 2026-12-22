//! P5-CORE-19: a plan answered is made again before it acts. What its items
//! free now is held to what they freed when shown, or to `--expect-bytes`,
//! within 1%; an item gone or replaced since fails on its own. A folder
//! holding a file the scan's excludes left out is no folder changed since
//! the scan: the walk that measures it leaves out what the scan's rules
//! left out, and counts it apart. These tests delete only the test's own
//! files (`--permanent`): nothing here moves anything to a Trash.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::glob::{Limits, Set};
use duscope_walk::{Attrs, IgnoreRules, WalkOptions, walk};
use globset::GlobBuilder;

use super::{CleanItem, Drift, Method, Priced, clean_execute, clean_plan, clean_recheck_until};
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
    let index = scanned(env, &root, &WalkOptions::default(), "{}");
    (root, index)
}

/// The saved scan of `root`, walked with `opts` and recorded as taken with
/// `options` (`scan_meta.options`), started now.
fn scanned(env: &TestEnv, root: &Path, opts: &WalkOptions, options: &str) -> Index {
    let started_at = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap();
    let mut arena = Arena::new(Attrs::Basic);
    walk(root, opts, |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let text = root.as_os_str().as_encoded_bytes().to_vec();
    let meta = ScanMeta {
        scan_id: ScanId::new(b"recheck", 1, [0; 8]),
        root: text.clone(),
        root_as_given: text,
        started_at,
        finished_at: started_at + 1,
        options: options.to_owned(),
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
    Index::open(&index_path(&dir, &meta.scan_id)).unwrap()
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

/// The walk options of a scan whose excludes are `globs`, each as the scan
/// compiles a pattern.
fn excluding(globs: &[&str]) -> WalkOptions {
    let globs: Vec<_> = globs
        .iter()
        .map(|glob| {
            GlobBuilder::new(glob)
                .literal_separator(true)
                .build()
                .unwrap()
        })
        .collect();
    WalkOptions {
        excludes: Set::new(&globs, Limits::of(false)).unwrap(),
        ..WalkOptions::default()
    }
}

/// `path` with the device and inode a handle to it signs.
fn signed(path: &Path) -> CleanItem {
    let meta = fs::symlink_metadata(path).unwrap();
    CleanItem {
        path: path.to_owned(),
        handle: Some((meta.dev(), meta.ino())),
    }
}

/// Sets `path`'s modification time `secs` seconds from now.
fn touched(path: &Path, secs: i64) {
    let now = std::time::SystemTime::now();
    let offset = std::time::Duration::from_secs(secs.unsigned_abs());
    let at = if secs < 0 { now - offset } else { now + offset };
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(at)
        .unwrap();
}

#[test]
fn p5_core_19_a_file_the_scans_excludes_left_out_is_counted_apart_not_as_a_change() {
    // A pattern of one name, one anchored at the scan's root and one of two
    // components: the last two match the log's path below the root, and
    // not its path below the folder planned.
    for (globs, options) in [
        (["**/*.log"], r#"{"excludes":["*.log"]}"#),
        (
            ["proj/build/*.log"],
            r#"{"excludes":["/proj/build/*.log"]}"#,
        ),
        (["**/build/*.log"], r#"{"excludes":["build/*.log"]}"#),
    ] {
        let env = TestEnv::new();
        let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
        let build = root.join("proj/build");
        fs::create_dir_all(&build).unwrap();
        fs::write(build.join("out.bin"), vec![1u8; 5000]).unwrap();
        fs::write(build.join("debug.log"), vec![2u8; 7000]).unwrap();
        let index = scanned(&env, &root, &excluding(&globs), options);
        assert!(
            index
                .lookup([&b"proj"[..], b"build", b"debug.log"])
                .is_none()
        );
        let caches = Caches::vendored();
        let q = ExplainQuery {
            caches: &caches,
            env: &no_env,
        };
        let scan = blocks(&build) + blocks(&build.join("out.bin"));
        let log = blocks(&build.join("debug.log"));
        let plan = clean_plan(
            &items(std::slice::from_ref(&build)),
            &index,
            &q,
            Method::Permanent,
        )
        .unwrap();
        assert_eq!(plan.priced, [Priced::Partly], "{options}");
        let item = &plan.plan.items[0];
        assert_eq!(item.frees_kind, Some("upper_bound"), "{options}");
        assert_eq!(item.frees_bytes, Some(scan + log), "{options}");
        // A handle to it plans: it is what the scan saw.
        clean_plan(&[signed(&build)], &index, &q, Method::Permanent).unwrap();
        // A file the excludes do not leave out is a change still.
        fs::write(build.join("new.bin"), vec![4u8; 9000]).unwrap();
        let plan = clean_plan(
            &items(std::slice::from_ref(&build)),
            &index,
            &q,
            Method::Permanent,
        )
        .unwrap();
        assert_eq!(plan.priced, [Priced::Changed], "{options}");
    }
}

#[test]
fn p5_core_19_an_ignore_file_leaves_out_what_it_did_and_one_changed_since_leaves_out_nothing() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    let build = root.join("build");
    fs::create_dir_all(&build).unwrap();
    fs::write(build.join("out.bin"), vec![1u8; 5000]).unwrap();
    fs::write(build.join("debug.log"), vec![2u8; 7000]).unwrap();
    fs::write(build.join("keep.log"), vec![3u8; 3000]).unwrap();
    let file = fs::canonicalize(env.tmp_dir()).unwrap().join("ignore");
    let text = b"*.log\n!keep.log\n";
    fs::write(&file, text).unwrap();
    touched(&file, -60);
    let mut ignore = IgnoreRules::new();
    ignore.add(text, &file).unwrap();
    let opts = WalkOptions {
        ignore,
        ..WalkOptions::default()
    };
    let options = format!(r#"{{"ignore_files":[{:?}]}}"#, file.to_str().unwrap());
    let index = scanned(&env, &root, &opts, &options);
    assert!(index.lookup([&b"build"[..], b"keep.log"]).is_some());
    assert!(index.lookup([&b"build"[..], b"debug.log"]).is_none());
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let plan = clean_plan(
        &items(std::slice::from_ref(&build)),
        &index,
        &q,
        Method::Permanent,
    )
    .unwrap();
    assert_eq!(plan.priced, [Priced::Partly]);
    let scan = blocks(&build) + blocks(&build.join("out.bin")) + blocks(&build.join("keep.log"));
    assert_eq!(
        plan.plan.items[0].frees_bytes,
        Some(scan + blocks(&build.join("debug.log")))
    );
    // Changed since the scan, it may not leave out what the scan left out:
    // nothing is left out, and the log reads as a change.
    touched(&file, 60);
    let plan = clean_plan(
        &items(std::slice::from_ref(&build)),
        &index,
        &q,
        Method::Permanent,
    )
    .unwrap();
    assert_eq!(plan.priced, [Priced::Changed]);
}
