//! P5-CORE-19: a plan answered is made again before it acts. What its items
//! free now is held to what they freed when shown, or to `--expect-bytes`,
//! within 1%; an item gone or replaced since fails on its own. A folder
//! holding a file the scan's excludes left out is no folder changed since
//! the scan: the walk that measures it leaves out what the scan's rules
//! left out, and counts it apart. These tests delete only the test's own
//! files (`--permanent`): nothing here moves anything to a Trash.
//!
//! An item whose figure no plan knows is held by itself, by its bytes on
//! disk as the plan's walk met them, and one refused since the answer reads
//! as refused. No plan is made when what it reads of the saved scan is
//! damaged: a row no scan writes, tables that disagree on a file's links,
//! or an item whose row the damage hides. No sound scan reads so.

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use duscope_testkit::TestEnv;
use duscope_walk::glob::{Limits, Set};
use duscope_walk::{Attrs, IgnoreRules, ScanEvent, VolumeClass, WalkOptions, walk};
use globset::GlobBuilder;

use super::{
    CleanItem, Drift, Method, Priced, clean_execute, clean_execute_until, clean_plan,
    clean_recheck_until,
};
use crate::CoreError;
use crate::arena::Arena;
use crate::index::writer::{AUTOMOUNT, EXCLUDED, EXCLUDED_CACHE};
use crate::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use crate::query::{ExplainQuery, TreeView};
use crate::rollup::roll_up;
use crate::rules::Caches;

/// Whether a volume of the scan compares names otherwise than byte for byte.
fn folds(index: &Index) -> bool {
    index
        .db()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM scan_volumes WHERE case_sensitive = 0 \
             OR normalization = 'insensitive')",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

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
    scanned_on(env, root, opts, options, None)
}

/// [`scanned`], every volume the walk meets taken for one of `fs`, its class
/// and its type's name, where given.
fn scanned_on(
    env: &TestEnv,
    root: &Path,
    opts: &WalkOptions,
    options: &str,
    fs: Option<(VolumeClass, &str)>,
) -> Index {
    let started_at = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap();
    let mut arena = Arena::new(Attrs::Basic);
    walk(root, opts, |mut event| {
        if let (ScanEvent::Volume(volume), Some((class, name))) = (&mut event, fs) {
            volume.class = class;
            name.clone_into(&mut volume.fs_type);
        }
        arena.push(event).unwrap();
    })
    .unwrap();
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

/// What neither plan knows the figure of is held by its bytes on disk: a
/// folder holding one the walk cannot read frees nobody knows what, and what
/// arrives beside the unread folder while the question waits would go with
/// it, unasked.
#[test]
fn p5_core_28b_an_item_with_no_figure_is_held_by_its_bytes_on_disk() {
    // As root, whom no mode stops, every folder is read.
    if duscope_walk::effective_uid() == 0 {
        return;
    }
    let env = TestEnv::new();
    let (root, index) = saved(&env, &["dl", "other"], 2_000_000);
    let shut = root.join("dl/shut");
    fs::create_dir(&shut).unwrap();
    fs::write(shut.join("s.bin"), b"s").unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let stop = std::sync::Arc::default();
    let list = items(&[root.join("dl"), root.join("other")]);
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
    let shown = clean_plan(&list, &index, &q, Method::Permanent).unwrap();
    let again = || clean_recheck_until(&shown, &list, &index, &q, &stop).unwrap();
    let same = again();
    // One block more, in an item of 2 MB: within 1%.
    fs::write(root.join("dl/b.bin"), b"b").unwrap();
    let little = again();
    fs::write(root.join("dl/b.bin"), vec![2u8; 500_000]).unwrap();
    let grown = again();
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();

    for plan in [&shown, &same, &little, &grown] {
        assert_eq!(plan.plan.items[0].frees_bytes, None);
        assert!(plan.plan.items[1].frees_bytes.is_some());
    }
    assert_eq!(shown.drift(&same, None), None);
    assert!(little.plan.items[0].allocated_bytes > shown.plan.items[0].allocated_bytes);
    assert_eq!(shown.drift(&little, None), None);
    let (then, now) = (
        shown.plan.items[0].allocated_bytes,
        grown.plan.items[0].allocated_bytes,
    );
    assert_eq!(
        now - then,
        blocks(&root.join("dl/b.bin")),
        "what arrived, and nothing else"
    );
    let other = shown.plan.items[1].frees_bytes.unwrap();
    let path = root.join("dl").to_string_lossy().into_owned();
    // What the plan frees is what is known of it; `dl` has an entry for the
    // figure no plan knows, then one for its bytes on disk.
    let drift = Drift {
        shown: other,
        now: other,
        expected: None,
        items: vec![(path.clone(), None, None), (path, Some(then), Some(now))],
    };
    assert_eq!(shown.drift(&grown, None), Some(drift));
    // --expect-bytes is met by no plan that holds an item with no figure,
    // whatever its bytes on disk.
    for figure in [other, then + other] {
        let drift = shown.drift(&same, Some(figure)).expect("not met");
        assert_eq!(drift.items, []);
    }
}

/// What holds an item with no figure is what each plan's own walk met of it.
/// Its bytes on disk come from the scan in the plan shown, which charges a
/// file's to its first link, here outside the item, and from the tree once
/// the item has changed, which counts the file: an empty file made in it is
/// no growth, and one that is not empty is one of its own size.
#[test]
fn p5_core_28b_an_item_with_no_figure_is_held_by_what_the_walk_met() {
    // As root, whom no mode stops, every folder is read.
    if duscope_walk::effective_uid() == 0 {
        return;
    }
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    let (first, part) = (root.join("first"), root.join("part"));
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(part.join("shut")).unwrap();
    fs::write(first.join("a.bin"), vec![1u8; 500_000]).unwrap();
    fs::hard_link(first.join("a.bin"), part.join("a.bin")).unwrap();
    fs::write(part.join("f.bin"), vec![1u8; 100_000]).unwrap();
    let mode = |mode| {
        fs::set_permissions(part.join("shut"), fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o000);
    let index = scanned(&env, &root, &WalkOptions::default(), "{}");
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let stop = std::sync::Arc::default();
    let list = items(std::slice::from_ref(&part));
    let met = ["", "shut", "a.bin", "f.bin"].map(|name| blocks(&part.join(name)));
    let met: u64 = met.iter().sum();
    let shown = clean_plan(&list, &index, &q, Method::Permanent).unwrap();
    let again = || clean_recheck_until(&shown, &list, &index, &q, &stop).unwrap();
    let new = part.join("new.bin");
    fs::write(&new, b"").unwrap();
    let empty = again();
    fs::write(&new, vec![2u8; 300_000]).unwrap();
    let grown = again();
    mode(0o755);
    assert_eq!(
        shown.plan.items[0].allocated_bytes,
        met - blocks(&part.join("a.bin")),
        "the scan charged a.bin to its other link"
    );
    for plan in [&empty, &grown] {
        assert_eq!(plan.plan.items[0].frees_bytes, None);
        assert!(plan.plan.items[0].allocated_bytes >= met);
    }
    assert_eq!(shown.drift(&empty, None), None);
    let path = part.to_string_lossy().into_owned();
    let drift = shown.drift(&grown, None).expect("300 kB arrived");
    let after = met + blocks(&new);
    assert_eq!(
        drift.items,
        [(path.clone(), None, None), (path, Some(met), Some(after))]
    );
}

/// A file with one link in a folder the scan's excludes kept it out of and
/// one beside it is in the scan's figures, so it is none of what a walk adds
/// to them, whichever of the two links the walk meets first: met under the
/// excluded folder first it counted twice, and a plan made again with
/// nothing changed had another figure.
#[test]
fn p5_core_28b_a_file_linked_in_an_excluded_folder_too_counts_once() {
    let deep = "a/b/c/d/e/f/g";
    for (file, link) in [
        (deep.to_owned(), "ex".to_owned()),
        ("a".to_owned(), format!("ex/{deep}")),
    ] {
        let env = TestEnv::new();
        let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
        let item = root.join("it");
        for dir in [&file, &link] {
            fs::create_dir_all(item.join(dir)).unwrap();
        }
        fs::write(item.join(&file).join("x.bin"), vec![1u8; 700_000]).unwrap();
        fs::hard_link(
            item.join(&file).join("x.bin"),
            item.join(&link).join("y.bin"),
        )
        .unwrap();
        let index = scanned(&env, &root, &excluding(&["**/ex"]), "{}");
        let caches = Caches::vendored();
        let q = ExplainQuery {
            caches: &caches,
            env: &no_env,
        };
        // Each folder's blocks and the file's, once each.
        let mut on_disk = blocks(&item) + blocks(&item.join(&file).join("x.bin"));
        for dir in [&file, &link] {
            let mut at = item.clone();
            for name in Path::new(dir) {
                at.push(name);
                on_disk += blocks(&at);
            }
        }
        let list = items(std::slice::from_ref(&item));
        for _ in 0..10 {
            let plan = clean_plan(&list, &index, &q, Method::Permanent).unwrap();
            assert_eq!(plan.changed_count(), 0);
            assert_eq!(
                plan.plan.items[0].allocated_bytes, on_disk,
                "{file} and {link}"
            );
        }
    }
}

/// Folders of `sizes` bytes each under a tree, the last `unknown` of them
/// holding one the walk cannot read; `change`, done to the tree while the
/// question waits; and how the plan drifted, in words, its root as `T`. The
/// known items are held together, and each item whose figure is not known by
/// itself.
fn drifted(sizes: &[usize], unknown: usize, change: &dyn Fn(&Path)) -> Option<String> {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    let dirs: Vec<PathBuf> = (0..sizes.len()).map(|n| root.join(n.to_string())).collect();
    let shut = &dirs[sizes.len() - unknown..];
    let mode = |mode: u32| {
        for dir in shut {
            fs::set_permissions(dir.join("shut"), fs::Permissions::from_mode(mode)).unwrap();
        }
    };
    for (dir, &size) in dirs.iter().zip(sizes) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("a.bin"), vec![1u8; size]).unwrap();
    }
    for dir in shut {
        fs::create_dir(dir.join("shut")).unwrap();
    }
    mode(0o000);
    let index = scanned(&env, &root, &WalkOptions::default(), "{}");
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let list = items(&dirs);
    let shown = clean_plan(&list, &index, &q, Method::Permanent).unwrap();
    change(&root);
    let now = clean_recheck_until(&shown, &list, &index, &q, &std::sync::Arc::default()).unwrap();
    mode(0o755);
    assert_eq!(shown.unread_count(), unknown);
    let drift = shown.drift(&now, None)?;
    let said = drift.message(&|n| format!("{n} bytes"), "moved");
    Some(said.replace(&*root.to_string_lossy(), "T"))
}

/// What one item frees unknown hides no change of another: the items whose
/// figures are known are held together, as they are beside none unknown, and
/// each other item by its own bytes on disk.
#[test]
fn p5_core_28b_an_item_with_no_figure_hides_no_change_of_another() {
    // As root, whom no mode stops, every folder is read.
    if duscope_walk::effective_uid() == 0 {
        return;
    }
    let write = |root: &Path, file: &str, size: usize| {
        fs::write(root.join(file), vec![2u8; size]).unwrap();
    };
    // Nothing, and within 1%, each by itself: no drift.
    for files in [&[][..], &["0/b", "1/b"]] {
        let little = |root: &Path| files.iter().for_each(|file| write(root, file, 1));
        assert_eq!(drifted(&[2_000_000, 2_000_000], 1, &little), None);
    }
    // A known item grows by less than 1% of the unknown one beside it.
    let said = drifted(&[100_000, 10_000_000], 1, &|root| {
        write(root, "0/b", 50_000);
    })
    .unwrap();
    assert!(said.contains("what the plan frees went from "), "{said}");
    assert!(
        said.contains(": T/0 from ") && !said.contains("T/1"),
        "{said}"
    );
    // And an unknown one by less than 1% of the known one.
    let said = drifted(&[10_000_000, 100_000], 1, &|root| {
        write(root, "1/b", 50_000);
    })
    .unwrap();
    assert!(!said.contains("what the plan frees"), "{said}");
    assert!(
        said.contains(": T/1 from ") && !said.contains("T/0"),
        "{said}"
    );
    // One grows by what another lost: of two unknown, and of one of each.
    let swap = |root: &Path| {
        write(root, "1/b", 400_000);
        write(root, "0/a.bin", 600_000);
    };
    let said = drifted(&[1_000_000, 1_000_000], 2, &swap).unwrap();
    assert!(
        said.contains(" 2 items ") && !said.contains("what the plan frees"),
        "{said}"
    );
    assert!(
        said.contains("T/0 from ") && said.contains("; T/1 from "),
        "{said}"
    );
    let said = drifted(&[1_000_000, 1_000_000], 1, &swap).unwrap();
    let (known, unknown) = said.split_once(". ").unwrap();
    assert!(
        known.contains(": T/0 from ") && !known.contains("T/1"),
        "{said}"
    );
    assert!(
        unknown.contains(": T/1 from ") && !unknown.contains("T/0"),
        "{said}"
    );
}

/// The sentence on the items whose figures are not known: alone, and after
/// the one on what the plan frees.
#[test]
fn p5_core_28b_the_message_names_an_item_with_no_figure_by_its_bytes_on_disk() {
    let size = |n: u64| format!("{n} bytes");
    let unknown = |path: &str| {
        let path = path.to_owned();
        [(path.clone(), None, None), (path, Some(100), Some(200))]
    };
    let mut drift = Drift {
        shown: 10,
        now: 10,
        expected: None,
        items: unknown("/t/a").to_vec(),
    };
    assert_eq!(
        drift.message(&size, "moved"),
        "while the question waited, the bytes on disk of 1 item whose freed bytes are not known \
         changed by more than 1%, so nothing was moved: /t/a from 100 bytes to 200 bytes"
    );
    drift.now = 50;
    drift
        .items
        .insert(0, ("/t/k".to_owned(), Some(2), Some(42)));
    for path in ["/t/b", "/t/c", "/t/d"] {
        drift.items.extend(unknown(path));
    }
    assert_eq!(
        drift.message(&size, "deleted"),
        "while the question waited, what the plan frees went from 10 bytes to 50 bytes, more \
         than 1%, so nothing was deleted: /t/k from 2 bytes to 42 bytes. The bytes on disk of 4 \
         items whose freed bytes are not known changed by more than 1% too: /t/a from 100 bytes \
         to 200 bytes; /t/b from 100 bytes to 200 bytes; /t/c from 100 bytes to 200 bytes; and 1 \
         more"
    );
}

/// An item that is refused only as the plan is made again after the answer
/// reads as one refused in the plan shown, with its reason, and keeps its
/// error: it stays where it is, counts as failed, and the others go.
#[test]
fn p5_core_28b_an_item_refused_since_the_answer_reads_as_refused() {
    let env = TestEnv::new();
    let (root, index) = saved(&env, &["x", "y"], 9000);
    let caches = Caches::vendored();
    let shown_to = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    // By then the item is the home, which no plan moves.
    let home = root.join("x");
    let at_home = |name: &str| (name == "HOME").then(|| home.clone().into_os_string());
    let now_to = ExplainQuery {
        caches: &caches,
        env: &at_home,
    };
    let list = items(&[root.join("x"), root.join("y")]);
    for (method, moved) in [(Method::Trash, "moved"), (Method::Permanent, "deleted")] {
        let shown = clean_plan(&list, &index, &shown_to, method).unwrap();
        assert_eq!((shown.refused_count(), shown.acting_count()), (0, 2));
        let mut now =
            clean_recheck_until(&shown, &list, &index, &now_to, &std::sync::Arc::default())
                .unwrap();
        let (x, y) = (&now.plan.items[0], &now.plan.items[1]);
        assert_eq!((x.action, x.reason), ("refused", Some("home")));
        assert_eq!(x.outcome, None);
        let error = x.error.as_ref().expect("why it stays");
        assert_eq!(error.code, "refused_path");
        assert_eq!(
            error.message,
            format!(
                "{} is refused now (home), as the plan was made again after the answer, so it \
                 was not {moved}",
                x.path
            )
        );
        assert_eq!(y, &shown.plan.items[1]);
        // The totals and the counts leave it out, as they do every refused
        // item, and what the other frees still answers the question.
        assert_eq!((now.refused_count(), now.acting_count()), (1, 1));
        assert_eq!(now.plan.total_allocated_bytes, y.allocated_bytes);
        assert_eq!(Some(now.plan.total_frees_bytes), y.frees_bytes);
        assert_eq!(shown.drift(&now, None), None);
        // --expect-bytes, met by the whole plan shown, is not by what is
        // left of it; the figure that moved is the one the plan showed.
        let total = shown.plan.total_frees_bytes;
        let drift = Drift {
            shown: total,
            now: now.plan.total_frees_bytes,
            expected: Some(total),
            items: Vec::new(),
        };
        assert_eq!(shown.drift(&now, Some(total)), Some(drift));
        if method == Method::Trash {
            continue;
        }
        // Stopped before it acts on `y`, the act still counts `x` after it.
        let list = items(&[root.join("y"), root.join("x")]);
        let shown = clean_plan(&list, &index, &shown_to, method).unwrap();
        let mut stopped =
            clean_recheck_until(&shown, &list, &index, &now_to, &std::sync::Arc::default())
                .unwrap();
        let outcome = clean_execute_until(&mut stopped, &AtomicBool::new(true));
        assert_eq!((outcome.deleted_count, outcome.failed_count), (0, 1));
        assert_eq!(stopped.unreached_count(), 1);
        assert!(root.join("y").exists());
        let outcome = clean_execute(&mut now);
        assert_eq!((outcome.deleted_count, outcome.failed_count), (1, 1));
        assert_eq!(now.unreached_count(), 0);
        let x = &now.plan.items[0];
        assert_eq!((x.action, x.reason), ("refused", Some("home")));
        assert_eq!(x.outcome, None, "no outcome, as for any refused item");
        assert!(x.error.is_some());
        assert_eq!(now.plan.items[1].outcome, Some("deleted"));
        assert!(root.join("x/a.bin").exists() && !root.join("y").exists());
    }
}

/// A plan is refused when what it reads of the saved scan is damaged: a
/// first one and the one made again after the answer, by either method.
#[test]
fn p5_core_28b_a_damaged_scan_makes_no_plan() {
    let env = TestEnv::new();
    let (root, index) = saved(&env, &["x", "y"], 9000);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    // A row that is not `x`'s own.
    let file = env.tmp_dir().join("damaged.db");
    fs::copy(index.file(), &file).unwrap();
    let db = rusqlite::Connection::open(&file).unwrap();
    let y = index.lookup([&b"y"[..]]).unwrap();
    let rows = db
        .execute("UPDATE files SET parent_id = id WHERE parent_id = ?1", [y])
        .unwrap();
    assert_eq!(rows, 1);
    drop(db);
    let list = items(&[root.join("x")]);
    for method in [Method::Trash, Method::Permanent] {
        let shown = clean_plan(&list, &index, &q, method).unwrap();
        let damaged = || Index::open(&file).unwrap();
        for (made, failed) in [
            ("first", clean_plan(&list, &damaged(), &q, method)),
            (
                "again",
                clean_recheck_until(&shown, &list, &damaged(), &q, &std::sync::Arc::default()),
            ),
        ] {
            let Err(CoreError::IndexCorrupt { file: named, .. }) = failed else {
                panic!("{method:?}, {made}: {failed:?}")
            };
            assert_eq!(named, file.display().to_string());
        }
    }
    assert!(root.join("x/a.bin").exists());
}

/// A value no scan writes, in a row the plan reads, is damage: a size below
/// 0, a file neither charged its bytes nor not, an error that is no error
/// number.
#[test]
#[allow(clippy::too_many_lines)] // a row of the table for each value
fn p5_core_28b_a_value_no_scan_writes_makes_no_plan() {
    let env = TestEnv::new();
    let (root, index) = saved(&env, &["x/sub", "y"], 9000);
    let x = index.lookup([&b"x"[..]]).unwrap();
    let sub = index.lookup([&b"x"[..], b"sub"]).unwrap();
    let file = index.lookup([&b"x"[..], b"sub", b"a.bin"]).unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let damaged = |set: &str, table: &str, id: u32| {
        let copy = env.tmp_dir().join("damaged.db");
        fs::copy(index.file(), &copy).unwrap();
        let db = rusqlite::Connection::open(&copy).unwrap();
        let rows = db.execute(&format!("UPDATE {table} SET {set} WHERE id = ?1"), [id]);
        assert_eq!(rows.unwrap(), 1);
        drop(db);
        Index::open(&copy).unwrap()
    };
    let (folder, own) = (root.join("x"), root.join("x/sub/a.bin"));
    for (item, set, table, id, said) in [
        (
            &own,
            "charged = -1",
            "files",
            file,
            "its charged -1 is neither 0 nor 1",
        ),
        (
            &own,
            "charged = 2",
            "files",
            file,
            "its charged 2 is neither 0 nor 1",
        ),
        (
            &own,
            "allocated = -1",
            "files",
            file,
            "its allocated -1 is negative",
        ),
        (
            &own,
            "apparent = -1",
            "files",
            file,
            "its apparent -1 is negative",
        ),
        (
            &folder,
            "allocated = -1",
            "files",
            file,
            "its allocated -1 is negative",
        ),
        (
            &folder,
            "apparent = -1",
            "files",
            file,
            "its apparent -1 is negative",
        ),
        (
            &folder,
            "allocated = -1",
            "dirs",
            x,
            "its allocated -1 is negative",
        ),
        (
            &folder,
            "apparent = -1",
            "dirs",
            sub,
            "its apparent -1 is negative",
        ),
        (
            &folder,
            "errors = -1",
            "dirs",
            x,
            "its errors -1 is no error number",
        ),
        (
            &folder,
            "errors = 0",
            "dirs",
            x,
            "its errors 0 is no error number",
        ),
        (
            &folder,
            "errors = -1",
            "dirs",
            sub,
            "its errors -1 is no error number",
        ),
    ] {
        let plan = clean_plan(
            &items(std::slice::from_ref(item)),
            &damaged(set, table, id),
            &q,
            Method::Permanent,
        );
        let Err(CoreError::IndexCorrupt { message, .. }) = plan else {
            panic!("{set} of {table} row {id}: {plan:?}")
        };
        assert_eq!(message, format!("{table} row {id}: {said}"));
    }
    let list = items(std::slice::from_ref(&folder));
    // A folder the scan says it did not enter holds no rows.
    for flag in [EXCLUDED, EXCLUDED_CACHE, AUTOMOUNT] {
        let marked = damaged(&format!("flags = flags | {flag}"), "dirs", x);
        let plan = clean_plan(&list, &marked, &q, Method::Permanent);
        let Err(CoreError::IndexCorrupt { message, .. }) = plan else {
            panic!("{flag}: {plan:?}")
        };
        assert!(
            message.contains("the scan listed it without entering it, yet its"),
            "{message}"
        );
    }
    for id in [x, sub] {
        let text = damaged("errors = 'x'", "dirs", id);
        let plan = clean_plan(&list, &text, &q, Method::Permanent);
        assert!(
            matches!(plan, Err(CoreError::IndexCorrupt { .. })),
            "{plan:?}"
        );
        // An error a scan writes is none.
        let unread = damaged("errors = 13", "dirs", id);
        clean_plan(&list, &unread, &q, Method::Permanent).unwrap();
    }
}

/// What the scan says of a file's links is held to what its other tables
/// say: `x/l.bin`'s other link is `y/l.bin`.
#[test]
fn p5_core_28b_links_damage_hides_make_no_exact_figure() {
    let env = TestEnv::new();
    for dir in ["x", "y"] {
        fs::create_dir_all(env.tmp_dir().join("tree").join(dir)).unwrap();
    }
    let linked = ["x/l.bin", "y/l.bin"].map(|name| env.tmp_dir().join("tree").join(name));
    fs::write(&linked[0], vec![1u8; 40_000]).unwrap();
    fs::hard_link(&linked[0], &linked[1]).unwrap();
    let (root, index) = saved(&env, &["x", "y"], 9000);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let id = |name: &str| index.lookup([&b"x"[..], name.as_bytes()]).unwrap();
    let (link, own) = (id("l.bin"), id("a.bin"));
    let plan_of = |path: &str, index: &Index| {
        clean_plan(&items(&[root.join(path)]), index, &q, Method::Permanent)
    };
    let damaged = |sql: &str| {
        let copy = env.tmp_dir().join("damaged.db");
        fs::copy(index.file(), &copy).unwrap();
        let db = rusqlite::Connection::open(&copy).unwrap();
        assert_eq!(db.execute(sql, []).unwrap(), 1, "{sql}");
        drop(db);
        Index::open(&copy).unwrap()
    };
    let frees = |index: &Index| {
        let plan = plan_of("x", index).unwrap();
        (
            plan.plan.items[0].frees_bytes,
            plan.plan.items[0].frees_kind,
        )
    };
    let sound = (
        Some(blocks(&root.join("x")) + blocks(&root.join("x/a.bin"))),
        Some("lower_bound"),
    );
    assert_eq!(frees(&index), sound);
    let odd = |file| {
        format!(
            "files row {file}: its nlink and shared_members do not agree on whether it has \
             another link"
        )
    };
    let count =
        |nlink: &str| format!("hardlinks: the nlink {nlink} of the group {link} is no link count");
    let hardlinks = |nlink: &str| format!("UPDATE hardlinks SET nlink = {nlink}");
    for (sql, paths, said) in [
        (
            format!("DELETE FROM shared_members WHERE id = {link}"),
            &["x", "x/l.bin"][..],
            odd(link),
        ),
        (
            format!("UPDATE shared_members SET link_first = NULL WHERE id = {link}"),
            &["x", "x/l.bin"],
            odd(link),
        ),
        (
            format!("UPDATE files SET nlink = 1 WHERE id = {link}"),
            &["x"],
            odd(link),
        ),
        (
            format!("UPDATE files SET nlink = 2 WHERE id = {own}"),
            &["x"],
            odd(own),
        ),
        (
            format!("UPDATE files SET charged = 0 WHERE id = {own}"),
            &["x/a.bin"],
            format!(
                "files row {own}: its bytes are charged to another entry, and it shares them \
                 with none"
            ),
        ),
        (hardlinks("0"), &["x", "x/l.bin"], count("0")),
        (hardlinks("-1"), &["x", "x/l.bin"], count("-1")),
        (
            hardlinks("4294967296"),
            &["x", "x/l.bin"],
            count("4294967296"),
        ),
    ] {
        for path in paths {
            let plan = plan_of(path, &damaged(&sql));
            let Err(CoreError::IndexCorrupt { message, .. }) = plan else {
                panic!("{path}, {sql}: {plan:?}")
            };
            assert_eq!(message, said, "{path}, {sql}");
        }
    }
    // A count an inode may have, and fewer than its link says it has.
    assert_eq!(frees(&damaged(&hardlinks("1"))), sound);
}

/// The links of a file on an overlay volume are in no table, as its inode
/// numbers say nothing there: no damage.
#[test]
fn p5_core_28b_links_on_an_overlay_volume_are_no_damage() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for dir in ["x", "y"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(root.join("x/l.bin"), vec![1u8; 40_000]).unwrap();
    fs::hard_link(root.join("x/l.bin"), root.join("y/l.bin")).unwrap();
    let overlay = Some((VolumeClass::Overlay, "overlay"));
    let index = scanned_on(&env, &root, &WalkOptions::default(), "{}", overlay);
    let members: u32 = index
        .db()
        .query_row("SELECT count(*) FROM shared_members", [], |row| row.get(0))
        .unwrap();
    assert_eq!(members, 0);
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    for path in ["x", "x/l.bin", "y", "y/l.bin"] {
        let list = items(&[root.join(path)]);
        let plan = clean_plan(&list, &index, &q, Method::Permanent).unwrap();
        assert_eq!(plan.priced, [Priced::Scan], "{path}");
    }
}

/// An item the scan has no row for was made since it, or damage hides its
/// row: the folder that should list it is then held to its own row, and a
/// damaged one makes no plan, the first or the one made again. `x` holds
/// the folder `hidden-dir` and the file `hidden.bin`, each of a name of its
/// own, beside another of its kind.
#[test]
fn p5_core_28b_an_item_damage_hides_makes_no_plan() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir().join("tree/x")).unwrap();
    for name in ["hidden.bin", "z.bin"] {
        fs::write(env.tmp_dir().join("tree/x").join(name), vec![1u8; 9000]).unwrap();
    }
    let (root, index) = saved(&env, &["x/hidden-dir", "x/z-dir"], 9000);
    let x = index.lookup([&b"x"[..]]).unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let copy = env.tmp_dir().join("damaged.db");
    let plans = |item: &str, made: Index| {
        let list = items(&[root.join(item)]);
        let shown = clean_plan(&list, &index, &q, Method::Permanent).unwrap();
        let stop = std::sync::Arc::default();
        let first = clean_plan(&list, &made, &q, Method::Permanent);
        let again = clean_recheck_until(&shown, &list, &Index::open(&copy).unwrap(), &q, &stop);
        [first, again]
    };
    let refused = |item: &str, what: &str| {
        for plan in plans(item, Index::open(&copy).unwrap()) {
            let corrupt = matches!(plan, Err(CoreError::IndexCorrupt { .. }));
            assert!(corrupt, "{item}, {what}: {plan:?}");
        }
    };
    let (folder, file) = ("CAST('hidden-dir' AS BLOB)", "CAST('hidden.bin' AS BLOB)");
    for (item, set) in [
        (
            "x/hidden-dir",
            format!("DELETE FROM dirs WHERE name = {folder}"),
        ),
        (
            "x/hidden-dir",
            format!("UPDATE dirs SET parent_id = 0 WHERE name = {folder}"),
        ),
        (
            "x/hidden-dir",
            format!("UPDATE dirs SET name = x'' WHERE name = {folder}"),
        ),
        (
            "x/hidden-dir",
            format!("UPDATE dirs SET name = 'hidden-dir' WHERE name = {folder}"),
        ),
        (
            "x/hidden-dir/a.bin",
            format!("UPDATE dirs SET parent_id = id WHERE name = {folder}"),
        ),
        (
            "x/hidden.bin",
            format!("DELETE FROM files WHERE name = {file}"),
        ),
        (
            "x/hidden.bin",
            format!("UPDATE files SET name = x'' WHERE name = {file}"),
        ),
        (
            "x/hidden.bin",
            format!("UPDATE files SET name = 'hidden.bin' WHERE name = {file}"),
        ),
        (
            "x/hidden.bin",
            format!("UPDATE dirs SET files_end = id WHERE id = {x}"),
        ),
    ] {
        fs::copy(index.file(), &copy).unwrap();
        let db = rusqlite::Connection::open(&copy).unwrap();
        assert_eq!(db.execute(&set, []).unwrap(), 1, "{set}");
        drop(db);
        refused(item, &set);
    }
    // One bit of a name, in the file's bytes: its last letter read as the
    // next. The folder's is in its row and in its entry of
    // `dirs_parent_name`, each damaged apart; the file's is in its row
    // alone, where it reads as the name of another file, which nothing
    // tells from a scan that saw one.
    let bytes = fs::read(index.file()).unwrap();
    let places = |name: &[u8]| -> Vec<usize> {
        (0..bytes.len())
            .filter(|&at| bytes[at..].starts_with(name))
            .map(|at| at + name.len() - 1)
            .collect()
    };
    let flip = |at: usize| {
        let mut bytes = bytes.clone();
        bytes[at] ^= 1;
        fs::write(&copy, bytes).unwrap();
    };
    let folder = places(b"hidden-dir");
    assert_eq!(folder.len(), 2, "{folder:?}");
    // Where the volume compares names otherwise than byte for byte, the
    // lookup goes on to each subdirectory's own row: the entry damaged alone
    // hides nothing there, and the plan is the sound scan's.
    let folds = folds(&index);
    let mut found = 0;
    for at in folder {
        flip(at);
        for item in ["x/hidden-dir", "x/hidden-dir/a.bin"] {
            for plan in plans(item, Index::open(&copy).unwrap()) {
                match plan {
                    Err(CoreError::IndexCorrupt { .. }) => {}
                    Ok(plan) if folds && plan.priced == [Priced::Scan] => found += 1,
                    other => panic!("{item}, one bit of the folder's name: {other:?}"),
                }
            }
        }
    }
    assert_eq!(found, if folds { 4 } else { 0 });
    let file = places(b"hidden.bin");
    assert_eq!(file.len(), 1, "{file:?}");
    flip(file[0]);
    for plan in plans("x/hidden.bin", Index::open(&copy).unwrap()) {
        assert_eq!(plan.unwrap().priced, [Priced::Unscanned]);
    }
    assert!(root.join("x/hidden.bin").exists() && root.join("x/hidden-dir/a.bin").exists());
}

/// `dirs_parent_name` lists the subdirectories of a folder and nothing else
/// there: a folder with more entries in it than subdirectories makes no plan.
#[test]
fn p5_core_28b_an_entry_of_another_folder_hides_no_item() {
    let env = TestEnv::new();
    let (root, index) = saved(&env, &["a", "p/twin-dir", "q/twin-dir"], 9000);
    let of = |folder: &str| {
        let parent = index.lookup([folder.as_bytes()]).unwrap();
        let twin = index.lookup([folder.as_bytes(), b"twin-dir"]).unwrap();
        (twin, parent, folder.to_owned())
    };
    let mut both = [of("p"), of("q")];
    both.sort();
    let [(first, from, _), (_, to, folder)] = both;
    // The first one's entry: its parent, its name, its id, a byte each but
    // for the name.
    let byte = |id: u32| u8::try_from(id).unwrap();
    assert!(from > 1 && to > 1, "an id SQLite writes as a byte");
    let entry = [&[byte(from)][..], b"twin-dir", &[byte(first)]].concat();
    let mut bytes = fs::read(index.file()).unwrap();
    let at: Vec<usize> = (0..bytes.len())
        .filter(|&at| bytes[at..].starts_with(&entry))
        .collect();
    assert_eq!(at.len(), 1, "{at:?}");
    bytes[at[0]] = byte(to);
    let copy = env.tmp_dir().join("damaged.db");
    fs::write(&copy, bytes).unwrap();
    let damaged = Index::open(&copy).unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let item = items(&[root.join(&folder).join("twin-dir")]);
    match clean_plan(&item, &damaged, &q, Method::Permanent) {
        Err(CoreError::IndexCorrupt { .. }) => {}
        // The lookup goes on to the rows there, which are sound.
        Ok(plan) if folds(&index) && plan.priced == [Priced::Scan] => {}
        other => panic!("{other:?}"),
    }
}

/// The plan made again reads the folder again: damage done to the scan while
/// the question waits is met, though the first plan held that folder.
#[test]
fn p5_core_28b_damage_done_while_the_question_waits_makes_no_plan() {
    let env = TestEnv::new();
    let (root, index) = saved(&env, &["x", "y"], 9000);
    let new = root.join("x/new.bin");
    fs::write(&new, b"new").unwrap();
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    let stop = std::sync::Arc::default();
    let list = items(std::slice::from_ref(&new));
    let shown = clean_plan(&list, &index, &q, Method::Permanent).unwrap();
    let again = clean_recheck_until(&shown, &list, &index, &q, &stop).unwrap();
    assert_eq!(shown.drift(&again, None), None);
    // The pages SQLite kept of the scan are let go, as it lets go of a large
    // scan's: a read then goes to the file.
    let x = index.lookup([&b"x"[..]]).unwrap();
    index.db().execute_batch("PRAGMA shrink_memory").unwrap();
    let db = rusqlite::Connection::open(index.file()).unwrap();
    let rows = db.execute("DELETE FROM files WHERE parent_id = ?1", [x]);
    assert_eq!(rows.unwrap(), 1);
    drop(db);
    let again = clean_recheck_until(&shown, &list, &index, &q, &stop);
    assert!(
        matches!(again, Err(CoreError::IndexCorrupt { .. })),
        "{again:?}"
    );
}

/// A sound scan is never damaged: in every folder of the reference tree, and
/// of a tree with names that are not UTF-8 (where the filesystem takes
/// them), hard links, a folder that cannot be read and an empty one, a name
/// that is not there is asked for, of either kind, and the folder planned.
#[test]
fn p5_core_28b_a_name_that_is_not_there_is_no_damage_in_a_sound_scan() {
    let env = TestEnv::new();
    let fixtures = fs::canonicalize(env.fixtures().root()).unwrap();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for dir in ["a/b/c", "a/empty", "shut/in"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for odd in [
        &b"caf\xe9"[..],
        b"\xff\xfe",
        b"a/\xed\xa0\x80",
        b"a/b/n\xc3\xa9",
    ] {
        let dir = root.join(std::ffi::OsStr::from_bytes(odd));
        if fs::create_dir(&dir).is_ok() {
            fs::write(dir.join("f"), b"f").unwrap();
            fs::write(dir.with_extension("bin"), b"f").unwrap();
        }
    }
    fs::write(root.join("a/one"), b"one").unwrap();
    for link in ["a/two", "a/b/three", "four"] {
        fs::hard_link(root.join("a/one"), root.join(link)).unwrap();
    }
    fs::set_permissions(root.join("shut"), fs::Permissions::from_mode(0o000)).unwrap();
    for root in [&fixtures, &root] {
        let index = scanned(&TestEnv::new(), root, &WalkOptions::default(), "{}");
        let (mut folders, never) = (0, AtomicBool::new(false));
        let caches = Caches::vendored();
        let q = ExplainQuery {
            caches: &caches,
            env: &no_env,
        };
        for id in (0..index.len()).filter(|&id| index.node(id).is_dir()) {
            let below = index.path(id);
            let path = root.join(std::ffi::OsStr::from_bytes(&below));
            let mut rel = index.below_root(&path).unwrap();
            let depth = rel.len();
            rel.push(b"no such name");
            let ended = index.search(rel.iter().copied());
            assert_eq!(ended, Err(Some((id, depth))), "{}", path.display());
            for dirs in [true, false] {
                index.hold_entries(id, dirs, &never);
                assert_eq!(index.failure(), None, "{}", path.display());
            }
            let list = items(std::slice::from_ref(&path));
            let plan = clean_plan(&list, &index, &q, Method::Permanent);
            assert!(plan.is_ok(), "{}: {plan:?}", path.display());
            folders += 1;
        }
        assert!(folders > 5, "{folders} folders of {}", root.display());
    }
    fs::set_permissions(root.join("shut"), fs::Permissions::from_mode(0o755)).unwrap();
}

/// A folder that has more than one hard link when `--permanent` comes to
/// empty it, the item or one in it, fails the item `refused_path`: the
/// person's to settle, with which folder it is and what was left.
#[test]
fn p5_core_28b_a_folder_with_another_link_fails_its_item() {
    let item = std::path::Path::new("/t/item");
    for folder in ["/t/item", "/t/item/sub"] {
        let error = super::removal_error(
            item,
            &duscope_walk::RemoveError::Linked {
                path: folder.into(),
            },
        );
        assert_eq!((error.code, error.fixable_by), ("refused_path", "user"));
        assert_eq!(
            error.message,
            format!(
                "{folder} has more than one hard link, and deleting what it holds would empty \
                 it under each of them: it and the directories above it in /t/item were left"
            )
        );
        assert_eq!(
            error.hint.as_deref(),
            Some("Run duscope clean again to plan what is there now")
        );
    }
}
