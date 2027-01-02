//! P4-CORE-01: `clean`'s plan, from a saved scan of a tree on disk. These
//! tests plan only: nothing here moves anything to a Trash, since the
//! library would use the test process's own `HOME` (the binary's tests, run
//! in the test environment, move files).
//!
//! P5-CORE-03: `--permanent` deletes the test's own files, and the race it
//! guards against is made to happen between [`clean_plan`] and
//! [`clean_execute`]: a directory swapped for a symbolic link to a directory
//! outside the scan's root.
//!
//! P5-CORE-04: an item that changed since the scan (a directory grown, a
//! file rewritten in place) is priced from the tree, and one from a handle
//! fails the plan.
//!
//! P5-CORE-15: what the plan frees is read in one pass over each table of
//! groups, against the statement for each group it replaced, and the pass
//! stops when the plan is given up on.
//!
//! P5-CORE-31: a tally of a directory's rows and a read of an item's
//! members that a damaged page or key ends early fail.
//!
//! P5-CORE-28A: each figure is held to its own item, one file by two paths
//! is one item, a row whose flags cannot be read fails the plan, and the
//! home and the index directory are refused.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use duscope_walk::{
    Attrs, Boundary, DirHandle, DirId, Entry, Flags, Kind, NameRef, Provider, RemoveError,
    ScanError, ScanEvent, Share, TrashError, VolumeInfo, WalkOptions, walk, walk_with,
};
use proptest::prelude::*;

#[cfg(target_os = "macos")]
use super::no_mount_in;
use super::{
    CleanItem, Method, UNEXPECTED, clean_execute, clean_plan, removal_error, trash_error,
    within_one_percent,
};
use crate::CoreError;
use crate::arena::{Arena, DirRec};
use crate::envelope::PlanItem;
use crate::index::reader::range::tests::{cut, rekey};
use crate::index::{AUTOMOUNT, Index, IndexWriter, ScanId, ScanMeta, index_path};
use crate::live::tests::{Deep, Limit, bound, counted};
use crate::query::tests::{grown, in_a_child, measurable, measuring};
use crate::query::{ExplainQuery, TreeView};
use crate::rollup::roll_up;
use crate::rules::Caches;

fn meta(root: &Path) -> ScanMeta {
    ScanMeta {
        scan_id: ScanId::new(b"clean", 1, [0; 8]),
        root: root.as_os_str().as_encoded_bytes().to_vec(),
        root_as_given: root.as_os_str().as_encoded_bytes().to_vec(),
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
    }
}

/// A tree on disk: a file, a second link of it, a directory with a file,
/// and a symbolic link; and its saved scan.
fn saved(env: &TestEnv) -> (PathBuf, Index) {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("dir")).unwrap();
    fs::write(root.join("a.bin"), vec![1u8; 9000]).unwrap();
    fs::hard_link(root.join("a.bin"), root.join("dir/a-again.bin")).unwrap();
    fs::write(root.join("dir/b.bin"), vec![2u8; 5000]).unwrap();
    symlink("a.bin", root.join("link")).unwrap();
    let mut arena = Arena::new(Attrs::Basic);
    walk(&root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let meta = meta(&root);
    let dir = env.tmp_dir().join("index");
    fs::create_dir_all(&dir).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &meta.scan_id)).unwrap();
    (root, index)
}

fn item(path: PathBuf) -> CleanItem {
    CleanItem { path, handle: None }
}

fn no_env(_: &str) -> Option<OsString> {
    None
}

/// Bytes on disk of `path` itself, as a scan counts them.
fn blocks(path: &Path) -> u64 {
    fs::symlink_metadata(path).unwrap().blocks() * 512
}

fn query(caches: &Caches) -> ExplainQuery<'_> {
    ExplainQuery {
        caches,
        env: &no_env,
    }
}

#[test]
fn p4_core_01_a_plan_takes_each_items_facts_from_the_saved_scan() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    // The file alone: its other link lies outside the plan, so deleting it
    // frees nothing.
    let plan = clean_plan(&[item(root.join("a.bin"))], &index, &q, Method::Trash).unwrap();
    let file = &plan.plan.items[0];
    assert_eq!(file.kind, "file");
    assert_eq!(file.nlink, Some(2));
    assert_eq!(file.links_outside_subtree, Some(1));
    assert_eq!(file.frees_bytes, Some(0));
    assert_eq!(file.frees_kind, Some("lower_bound"));
    // The directory alone holds that other link and its own file: it frees
    // the file and itself, the link's bytes kept by a.bin.
    let plan = clean_plan(&[item(root.join("dir"))], &index, &q, Method::Trash).unwrap();
    let dir = &plan.plan.items[0];
    assert_eq!(dir.kind, "dir");
    assert_eq!(
        dir.frees_bytes,
        Some(blocks(&root.join("dir")) + blocks(&root.join("dir/b.bin")))
    );
    assert_eq!(dir.frees_kind, Some("lower_bound"));
    let plan = clean_plan(
        &[item(root.join("a.bin")), item(root.join("dir"))],
        &index,
        &q,
        Method::Trash,
    )
    .unwrap();
    let items = &plan.plan.items;
    assert_eq!(plan.acting_count(), 2);
    assert_eq!(
        plan.plan.total_allocated_bytes,
        items[0].allocated_bytes + items[1].allocated_bytes
    );
    assert!(
        items
            .iter()
            .all(|i| i.outcome.is_none() && i.error.is_none())
    );
    assert!(plan.plan.confirmation_required);
}

#[test]
fn p4_core_01_two_links_both_in_the_plan_free_their_bytes_once() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = clean_plan(
        &[item(root.join("a.bin")), item(root.join("dir/a-again.bin"))],
        &index,
        &q,
        Method::Trash,
    )
    .unwrap();
    let items = &plan.plan.items;
    // Whichever link the scan charged frees the file; the other frees 0.
    assert_eq!(plan.plan.total_frees_bytes, blocks(&root.join("a.bin")));
    assert!(
        items.iter().all(|i| i.frees_kind == Some("exact")),
        "{items:?}"
    );
    // The file and the directory that holds its other link: every byte of
    // the three.
    let plan = clean_plan(
        &[item(root.join("a.bin")), item(root.join("dir"))],
        &index,
        &q,
        Method::Trash,
    )
    .unwrap();
    assert_eq!(
        plan.plan.total_frees_bytes,
        blocks(&root.join("a.bin")) + blocks(&root.join("dir")) + blocks(&root.join("dir/b.bin"))
    );
}

#[test]
fn p4_core_01_an_item_made_since_the_scan_is_planned_from_disk() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    fs::write(root.join("new.bin"), vec![3u8; 7000]).unwrap();
    fs::create_dir(root.join("new")).unwrap();
    fs::write(root.join("new/c.bin"), vec![4u8; 6000]).unwrap();
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = clean_plan(
        &[item(root.join("new.bin")), item(root.join("new"))],
        &index,
        &q,
        Method::Trash,
    )
    .unwrap();
    let items = &plan.plan.items;
    assert_eq!(plan.acting_count(), 2);
    assert_eq!(items[0].allocated_bytes, blocks(&root.join("new.bin")));
    assert_eq!(items[0].frees_kind, Some("upper_bound"));
    // The directory with what is under it, which it frees at most
    // (P5-CORE-04: a directory priced from the tree counts in the totals).
    assert_eq!(
        items[1].allocated_bytes,
        blocks(&root.join("new")) + blocks(&root.join("new/c.bin"))
    );
    assert_eq!(items[1].frees_bytes, Some(items[1].allocated_bytes));
    assert_eq!(items[1].frees_kind, Some("upper_bound"));
}

#[test]
fn p4_core_01_refusals_in_a_saved_scan() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let outside = fs::canonicalize(env.tmp_dir()).unwrap().join("outside.txt");
    fs::write(&outside, b"x").unwrap();
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = clean_plan(
        &[item(root.join("link")), item(outside)],
        &index,
        &q,
        Method::Trash,
    )
    .unwrap();
    let reasons: Vec<Option<&str>> = plan.plan.items.iter().map(|i| i.reason).collect();
    assert_eq!(reasons, [Some("symlink"), Some("outside_root")]);
    assert_eq!(plan.refused_count(), 2);
    assert_eq!(plan.plan.total_allocated_bytes, 0);
    // The scan's root, alone: it holds every other item.
    let plan = clean_plan(&[item(root.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.plan.items[0].reason, Some("root"));
}

#[test]
fn p4_core_01_overlap_a_missing_path_and_a_changed_handle_fail_the_plan() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = |items: &[CleanItem]| clean_plan(items, &index, &q, Method::Trash);
    assert!(matches!(
        plan(&[item(root.join("dir")), item(root.join("dir/b.bin"))]),
        Err(CoreError::CleanOverlap(_))
    ));
    assert!(matches!(
        plan(&[item(root.join("a.bin")), item(root.join("a.bin"))]),
        Err(CoreError::CleanOverlap(_))
    ));
    // Two links of one file are two items.
    assert!(plan(&[item(root.join("a.bin")), item(root.join("dir/a-again.bin"))]).is_ok());
    // A volume that compares names without case gives the directory a
    // second path: still one item.
    if root.join("DIR").exists() {
        assert!(matches!(
            plan(&[item(root.join("dir")), item(root.join("DIR"))]),
            Err(CoreError::CleanOverlap(_))
        ));
        assert!(matches!(
            plan(&[item(root.join("dir")), item(root.join("DIR/b.bin"))]),
            Err(CoreError::CleanOverlap(_))
        ));
    }
    assert!(matches!(
        plan(&[item(root.join("gone"))]),
        Err(CoreError::ScanNotFound(_))
    ));
    let meta = fs::symlink_metadata(root.join("a.bin")).unwrap();
    let signed = CleanItem {
        path: root.join("a.bin"),
        handle: Some((meta.dev(), meta.ino())),
    };
    assert!(plan(std::slice::from_ref(&signed)).is_ok());
    let stale = CleanItem {
        handle: Some((meta.dev(), meta.ino() + 1)),
        ..signed
    };
    assert!(matches!(plan(&[stale]), Err(CoreError::PathChanged(_))));
}

#[test]
fn p5_core_03_expect_bytes_holds_within_one_percent_either_way() {
    // The bounds themselves pass; a byte past either fails.
    for (bytes, expected, within) in [
        (10_000, 10_000, true),
        (9_900, 10_000, true),
        (9_899, 10_000, false),
        (10_100, 10_000, true),
        (10_101, 10_000, false),
        (0, 0, true),
        (1, 0, false),
        // 1% of 99 is under a byte: only 99 itself.
        (98, 99, false),
        (99, 99, true),
        (u64::MAX, u64::MAX, true),
        (u64::MAX - u64::MAX / 100, u64::MAX, true),
        (u64::MAX - u64::MAX / 100 - 1, u64::MAX, false),
    ] {
        assert_eq!(
            within_one_percent(bytes, expected),
            within,
            "{bytes} against {expected}"
        );
    }
    // Against a plan's own total: the smallest and largest --expect-bytes
    // it meets.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = clean_plan(&[item(root.join("dir"))], &index, &q, Method::Permanent).unwrap();
    let total = plan.plan.total_frees_bytes;
    assert!(total > 0);
    let lowest = (100 * total).div_ceil(101);
    let highest = 100 * total / 99;
    assert!(plan.meets(total) && plan.meets(lowest) && plan.meets(highest));
    assert!(!plan.meets(lowest - 1) && !plan.meets(highest + 1));
}

#[test]
fn p5_core_03_a_permanent_plan_deletes_and_counts_what_it_freed() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    // The file, and the directory that holds its other link: the inode is
    // freed once, by whichever link goes last.
    let freed =
        blocks(&root.join("a.bin")) + blocks(&root.join("dir")) + blocks(&root.join("dir/b.bin"));
    let mut plan = clean_plan(
        &[item(root.join("a.bin")), item(root.join("dir"))],
        &index,
        &q,
        Method::Permanent,
    )
    .unwrap();
    assert_eq!(plan.plan.method, "permanent");
    assert!(plan.plan.items.iter().all(|i| i.action == "permanent"));
    assert_eq!(plan.acting_count(), 2);
    assert_eq!(plan.plan.total_frees_bytes, freed);
    let outcome = clean_execute(&mut plan);
    assert_eq!(outcome.deleted_count, 2);
    assert_eq!(outcome.failed_count, 0);
    assert_eq!((outcome.trashed_count, outcome.trashed_bytes), (0, 0));
    assert_eq!(outcome.freed_bytes, freed);
    assert!(
        plan.plan
            .items
            .iter()
            .all(|i| i.outcome == Some("deleted") && i.error.is_none())
    );
    assert!(fs::symlink_metadata(root.join("a.bin")).is_err());
    assert!(fs::symlink_metadata(root.join("dir")).is_err());
    // The symbolic link to a.bin is another entry, left dangling.
    assert!(fs::symlink_metadata(root.join("link")).is_ok());
}

/// Replaces `path` with a symbolic link to `to`, keeping what was there at
/// `away`.
fn swap_for_link(path: &Path, away: &Path, to: &Path) {
    fs::rename(path, away).unwrap();
    symlink(to, path).unwrap();
}

#[test]
fn p5_core_03_a_directory_swapped_for_a_symlink_after_the_plan_removes_nothing_outside() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let outside = fs::canonicalize(env.tmp_dir()).unwrap().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.bin"), vec![8u8; 6000]).unwrap();
    // A second link of dir/b.bin outside: the same device and inode, so only
    // the walk that never follows a link keeps it.
    fs::hard_link(root.join("dir/b.bin"), outside.join("b.bin")).unwrap();
    let caches = Caches::vendored();
    let q = query(&caches);

    // The directory itself, planned, then swapped for a link to outside.
    let mut plan = clean_plan(&[item(root.join("dir"))], &index, &q, Method::Permanent).unwrap();
    swap_for_link(&root.join("dir"), &root.join("dir.away"), &outside);
    let outcome = clean_execute(&mut plan);
    assert_eq!(
        (
            outcome.deleted_count,
            outcome.failed_count,
            outcome.freed_bytes
        ),
        (0, 1, 0)
    );
    let failed = &plan.plan.items[0];
    assert_eq!(failed.outcome, Some("failed"));
    assert_eq!(failed.error.as_ref().unwrap().code, "path_changed");
    assert!(
        fs::symlink_metadata(root.join("dir"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(outside.join("precious.bin")).unwrap(), [8u8; 6000]);
    assert_eq!(fs::read(outside.join("b.bin")).unwrap(), [2u8; 5000]);
    assert_eq!(fs::read(root.join("dir.away/b.bin")).unwrap(), [2u8; 5000]);
    fs::remove_file(root.join("dir")).unwrap();
    fs::rename(root.join("dir.away"), root.join("dir")).unwrap();

    // A file under it, planned, then its directory swapped for the link: the
    // file outside is the same inode, and stays.
    let mut plan = clean_plan(
        &[item(root.join("dir/b.bin"))],
        &index,
        &q,
        Method::Permanent,
    )
    .unwrap();
    swap_for_link(&root.join("dir"), &root.join("dir.away"), &outside);
    let outcome = clean_execute(&mut plan);
    assert_eq!((outcome.deleted_count, outcome.failed_count), (0, 1));
    let error = plan.plan.items[0].error.as_ref().unwrap();
    assert_eq!(error.code, "path_changed");
    assert!(error.message.contains("on the way to"), "{}", error.message);
    assert_eq!(fs::read(outside.join("b.bin")).unwrap(), [2u8; 5000]);
    assert_eq!(fs::read(root.join("dir.away/b.bin")).unwrap(), [2u8; 5000]);
    assert_eq!(fs::metadata(outside.join("b.bin")).unwrap().nlink(), 2);
    assert_eq!(fs::read(outside.join("precious.bin")).unwrap(), [8u8; 6000]);
}

#[test]
fn p5_core_03_a_directory_whose_mount_cannot_be_told_is_refused() {
    let item = Path::new("/home/u/chroot");
    let unknown = |path: &Path| RemoveError::MountUnknown {
        path: path.to_owned(),
        source: std::io::ErrorKind::NotFound.into(),
    };
    // The item itself: nothing in it was deleted.
    let error = removal_error(item, &unknown(item));
    assert_eq!(
        (error.code, error.retryable, error.fixable_by),
        ("refused_path", false, "user")
    );
    assert!(
        error
            .message
            .starts_with("cannot tell whether /home/u/chroot is a mount point")
            && error.message.ends_with("so nothing in it was deleted"),
        "{}",
        error.message
    );
    // The Trash refuses a directory whose mounts cannot be told too.
    assert_eq!(
        error.hint.as_deref(),
        Some("Run duscope clean again where the system's mount table can be read")
    );
    // A directory under it: it stays with the directories above it.
    let error = removal_error(item, &unknown(&item.join("home/data")));
    assert_eq!(error.code, "refused_path");
    assert!(
        error
            .message
            .contains("/home/u/chroot/home/data is a mount point")
            && error
                .message
                .ends_with("so it and the directories above it in /home/u/chroot were left"),
        "{}",
        error.message
    );
}

#[test]
fn p5_core_03_a_subvolume_is_left_to_btrfs_subvolume_delete_and_a_mount_to_umount() {
    let item = Path::new("/srv/data");
    // A btrfs subvolume, not mounted on its own: no umount applies.
    let sub = item.join("snapshots/1");
    let error = removal_error(item, &RemoveError::Subvolume { path: sub.clone() });
    assert_eq!(
        (error.code, error.retryable, error.fixable_by),
        ("refused_path", false, "user")
    );
    assert_eq!(
        error.message,
        "/srv/data/snapshots/1 is a btrfs subvolume, which clean never crosses: it and the \
         directories above it in /srv/data were left"
    );
    assert_eq!(
        error.hint.as_deref(),
        Some("Run btrfs subvolume delete /srv/data/snapshots/1 first, then duscope clean again")
    );
    // A mount point, a subvolume mounted on its own among them.
    let error = removal_error(item, &RemoveError::Mount { path: sub });
    assert_eq!(error.code, "refused_path");
    assert_eq!(
        error.hint.as_deref(),
        Some("Run umount /srv/data/snapshots/1 first, then duscope clean again")
    );
}

#[test]
fn p5_core_05_a_move_to_the_trash_that_finds_the_item_changed_is_path_changed() {
    // `duscope-walk` checks the item as it moves it, and names the item or
    // the directory on the way to it that was replaced: either way the item
    // is not what the plan saw, and a new plan is the answer.
    let item = "/home/u/proj/target";
    for path in [PathBuf::from(item), PathBuf::from("/home/u/proj")] {
        let error = trash_error(item, TrashError::Changed { path });
        assert_eq!(
            (error.code, error.retryable, error.fixable_by),
            ("path_changed", true, "agent")
        );
        assert_eq!(
            error.message,
            format!("{item} is not what the plan saw: it has gone or been replaced")
        );
        assert_eq!(
            error.hint.as_deref(),
            Some("Run duscope clean again to plan what is there now")
        );
    }
    let error = trash_error(item, TrashError::Unavailable("no Trash here".to_owned()));
    assert_eq!(
        (error.code, error.message.as_str()),
        ("trash_unavailable", "no Trash here")
    );
    assert!(error.hint.unwrap().contains("--permanent"));
    let error = trash_error(item, TrashError::Failed("cannot move it".to_owned()));
    assert_eq!(
        (error.code, error.message.as_str(), error.hint),
        ("io_error", "cannot move it", None)
    );
}

#[test]
fn p5_sec_10_an_item_macos_moves_only_by_path_is_left_to_finder() {
    // Where the volume has a Trash, Finder moves the item there; where it
    // has none, the hint is still true.
    let item = "/Volumes/CARD/DCIM";
    let error = trash_error(item, TrashError::ByPathOnly("not moved".to_owned()));
    assert_eq!(
        (
            error.code,
            error.message.as_str(),
            error.retryable,
            error.fixable_by
        ),
        ("trash_unavailable", "not moved", false, "user")
    );
    assert_eq!(
        error.hint.as_deref(),
        Some(
            "Move it to the Trash in Finder, if its volume has one; duscope clean --permanent \
             deletes it for good"
        )
    );
}

#[test]
fn p5_mcp_01_an_item_that_frees_other_than_its_figure_is_refused() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan_of = || {
        clean_plan(
            &[item(root.join("dir/b.bin")), item(root.join("link"))],
            &index,
            &q,
            Method::Trash,
        )
        .unwrap()
    };
    let mut plan = plan_of();
    let frees = plan.plan.items[0].frees_bytes.unwrap();
    assert!(frees > 0);
    let (allocated, total) = (plan.plan.total_allocated_bytes, plan.plan.total_frees_bytes);
    // Within 1%, the item stays, and one refused already keeps its reason.
    plan.refuse_unexpected(&[frees, 1234]);
    assert_eq!(plan.plan.items[0].action, "trash");
    assert_eq!(plan.plan.items[1].reason, Some("symlink"));
    assert_eq!(plan.plan.total_frees_bytes, total);
    assert_eq!(plan.plan.total_allocated_bytes, allocated);
    // Off by more than 1%, it is refused, its figures kept for the reader,
    // and the plan counts what is left.
    let mut plan = plan_of();
    plan.refuse_unexpected(&[frees * 2, 1234]);
    assert_eq!(plan.plan.items[0].action, "refused");
    assert_eq!(plan.plan.items[0].reason, Some(super::UNEXPECTED));
    assert_eq!(plan.plan.items[0].frees_bytes, Some(frees));
    assert_eq!(plan.plan.items[1].reason, Some("symlink"));
    assert_eq!(plan.refused_count(), 2);
    assert_eq!(
        (plan.plan.total_allocated_bytes, plan.plan.total_frees_bytes),
        (0, 0)
    );
    // A size no saved scan knows meets no figure, 0 included: a directory
    // made since the scan is refused whatever it holds.
    let fresh = root.join("made-since");
    fs::create_dir(&fresh).unwrap();
    fs::write(fresh.join("big.bin"), vec![7u8; 64 * 1024]).unwrap();
    let walked = blocks(&fresh) + blocks(&fresh.join("big.bin"));
    for expected in [0, 1, 64 * 1024, walked] {
        let mut plan = clean_plan(&[item(fresh.clone())], &index, &q, Method::Trash).unwrap();
        // P5-CORE-04: priced from the tree, its walk's figure, at most.
        assert_eq!(plan.plan.items[0].frees_bytes, Some(walked));
        assert_eq!(plan.plan.items[0].frees_kind, Some("upper_bound"));
        assert_eq!(plan.plan.items[0].action, "trash");
        plan.refuse_unexpected(&[expected]);
        assert_eq!(plan.plan.items[0].action, "refused", "{expected}");
        assert_eq!(plan.plan.items[0].reason, Some(super::UNEXPECTED));
        assert_eq!(plan.acting_count(), 0);
    }
}

/// Scans the tree at `root` into a saved scan in `env`'s scratch directory.
fn scan_of(env: &TestEnv, root: &Path) -> Index {
    let mut arena = Arena::new(Attrs::Basic);
    walk(root, &WalkOptions::default(), |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let meta = meta(root);
    let dir = env.tmp_dir().join("index");
    fs::create_dir_all(&dir).unwrap();
    let id = IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    Index::open(&index_path(&dir, &id)).unwrap()
}

/// Appends `n` bytes to the file at `path`: the same inode, grown.
fn grow(path: &Path, n: usize) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(&vec![6u8; n]).unwrap();
}

/// Rewrites the file at `path` in place with bytes of its own length, and
/// moves its modification time `ahead`: only that time tells.
fn rewrite(path: &Path, ahead: Duration) {
    let len = fs::metadata(path).unwrap().len();
    let was = fs::metadata(path).unwrap().modified().unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.write_all(&vec![4u8; usize::try_from(len).unwrap()])
        .unwrap();
    file.set_modified(was + ahead).unwrap();
}

/// A path's item with the handle of what is there now.
fn signed(path: &Path) -> CleanItem {
    let meta = fs::symlink_metadata(path).unwrap();
    CleanItem {
        path: path.to_owned(),
        handle: Some((meta.dev(), meta.ino())),
    }
}

#[test]
fn p5_core_04_a_directory_grown_since_the_scan_is_priced_live() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let dir = root.join("dir");
    // As the scan saw it: its figures, a.bin keeping the link's bytes.
    let plan = clean_plan(&[item(dir.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    let scanned = plan.plan.items[0].clone();
    assert_eq!(scanned.frees_kind, Some("lower_bound"));
    assert_eq!(
        scanned.frees_bytes,
        Some(blocks(&dir) + blocks(&dir.join("b.bin")))
    );

    // A file made in it since: the walk's bytes, every inode under it once,
    // which it frees at most; the plan counts them.
    fs::write(dir.join("grown.bin"), vec![5u8; 50 * 1024]).unwrap();
    let live = blocks(&dir)
        + blocks(&dir.join("a-again.bin"))
        + blocks(&dir.join("b.bin"))
        + blocks(&dir.join("grown.bin"));
    let plan = clean_plan(&[item(dir.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
    let item0 = &plan.plan.items[0];
    assert_eq!(
        (item0.allocated_bytes, item0.frees_bytes, item0.frees_kind),
        (live, Some(live), Some("upper_bound"))
    );
    assert_eq!((item0.action, item0.reason), ("trash", None));
    assert_eq!(
        (plan.plan.total_allocated_bytes, plan.plan.total_frees_bytes),
        (live, live)
    );
    assert!(live >= scanned.allocated_bytes + 50 * 1024, "{live}");

    // Deeper down, where neither the directory's own time nor its entries
    // move: a file under a folder under it, rewritten in place at its own
    // length, changes the newest time under it.
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("deep");
    fs::create_dir_all(top.join("proj/sub")).unwrap();
    fs::write(top.join("proj/sub/deep.bin"), vec![3u8; 9000]).unwrap();
    let deep_index = scan_of(&env, &top);
    let proj = top.join("proj");
    let plan = clean_plan(&[item(proj.clone())], &deep_index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    assert_eq!(plan.plan.items[0].frees_kind, Some("exact"));
    rewrite(&top.join("proj/sub/deep.bin"), Duration::from_secs(60));
    let plan = clean_plan(&[item(proj.clone())], &deep_index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
    assert_eq!(plan.plan.items[0].frees_kind, Some("upper_bound"));
    assert_eq!(
        plan.plan.items[0].frees_bytes,
        Some(blocks(&proj) + blocks(&proj.join("sub")) + blocks(&proj.join("sub/deep.bin")))
    );
}

#[test]
fn p5_core_04_a_file_rewritten_in_place_is_priced_live() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let file = root.join("dir/b.bin");
    let ino = fs::metadata(&file).unwrap().ino();
    let plan_of = || clean_plan(&[item(file.clone())], &index, &q, Method::Trash).unwrap();
    let plan = plan_of();
    assert_eq!(plan.changed_count(), 0);
    assert_eq!(plan.plan.items[0].frees_kind, Some("exact"));

    // The same bytes' length, written again: its modification time alone
    // differs from its row.
    rewrite(&file, Duration::from_secs(60));
    let plan = plan_of();
    assert_eq!(plan.changed_count(), 1);
    let item0 = &plan.plan.items[0];
    assert_eq!(
        (item0.allocated_bytes, item0.frees_bytes, item0.frees_kind),
        (blocks(&file), Some(blocks(&file)), Some("upper_bound"))
    );

    // Grown in place, the same inode: its size now, from the plan's stat.
    grow(&file, 60 * 1024);
    assert_eq!(fs::metadata(&file).unwrap().ino(), ino);
    let plan = plan_of();
    assert_eq!(plan.changed_count(), 1);
    let item0 = &plan.plan.items[0];
    assert!(blocks(&file) >= 65 * 1024, "{}", blocks(&file));
    assert_eq!(
        (item0.allocated_bytes, item0.frees_bytes, item0.frees_kind),
        (blocks(&file), Some(blocks(&file)), Some("upper_bound"))
    );
    assert_eq!(plan.plan.total_frees_bytes, blocks(&file));
    assert_eq!((item0.action, item0.reason), ("trash", None));
}

#[test]
fn p5_core_04_a_drifted_handle_item_is_path_changed() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let (dir, file) = (root.join("dir"), root.join("dir/b.bin"));
    // As the scan saw them, their handles plan.
    let plan = clean_plan(&[signed(&dir)], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    assert!(clean_plan(&[signed(&file)], &index, &q, Method::Trash).is_ok());

    // The file grown in place: the same device and inode, so the handle
    // still names it, but not what the scan saw, nor is its directory.
    grow(&file, 40 * 1024);
    for path in [&file, &dir] {
        match clean_plan(&[signed(path)], &index, &q, Method::Trash) {
            Err(CoreError::PathChanged(message)) => assert!(
                message.contains("has changed since the saved scan"),
                "{message}"
            ),
            other => panic!("{}: {other:?}", path.display()),
        }
    }
    // Beside an unchanged item, the whole plan fails, as clean acts on all
    // of a list or none.
    assert!(matches!(
        clean_plan(
            &[signed(&root.join("a.bin")), signed(&dir)],
            &index,
            &q,
            Method::Trash
        ),
        Err(CoreError::PathChanged(_))
    ));
    // By path, the same items are priced from the tree.
    let plan = clean_plan(
        &[item(file), item(root.join("a.bin"))],
        &index,
        &q,
        Method::Trash,
    )
    .unwrap();
    assert_eq!(plan.changed_count(), 1);
}

#[test]
fn p5_core_04_a_directory_the_scan_did_not_enter_is_measured_and_has_not_changed() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("proj");
    fs::create_dir_all(top.join("app/cache/deeper")).unwrap();
    fs::write(top.join("app/main.rs"), vec![1u8; 3000]).unwrap();
    fs::write(top.join("app/cache/blob.bin"), vec![2u8; 40 * 1024]).unwrap();
    fs::write(top.join("app/cache/deeper/more.bin"), vec![2u8; 20 * 1024]).unwrap();
    // Scanned with app/cache listed and not entered.
    let mut arena = Arena::new(Attrs::Basic);
    let opts = WalkOptions {
        excludes: duscope_walk::glob::Set::new(
            [&globset::Glob::new("app/cache").unwrap()],
            duscope_walk::glob::Limits::Shell,
        )
        .unwrap(),
        ..WalkOptions::default()
    };
    walk(&top, &opts, |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let meta = meta(&top);
    let dir = env.tmp_dir().join("index");
    fs::create_dir_all(&dir).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &meta.scan_id)).unwrap();
    let caches = Caches::vendored();
    let q = query(&caches);
    let app = top.join("app");
    let cache = app.join("cache");

    // The folder that holds it: what the scan read has not changed, and it
    // plans from a handle, but moving it moves what the scan never read. Its
    // figure is the scan's and what a walk found there, at most, and no
    // figure a caller read before the walk is held to account by it.
    let plan = clean_plan(&[signed(&app)], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    let read = blocks(&app) + blocks(&app.join("main.rs")) + blocks(&cache);
    let never_read = blocks(&cache.join("blob.bin"))
        + blocks(&cache.join("deeper"))
        + blocks(&cache.join("deeper/more.bin"));
    let item0 = &plan.plan.items[0];
    assert_eq!(
        (item0.allocated_bytes, item0.frees_bytes, item0.frees_kind),
        (
            read + never_read,
            Some(read + never_read),
            Some("upper_bound")
        )
    );
    assert_eq!(plan.plan.total_frees_bytes, read + never_read);
    assert!(plan.unmeasured(0));
    let mut own_figure = clean_plan(&[signed(&app)], &index, &q, Method::Trash).unwrap();
    own_figure.refuse_unexpected(&[read + never_read]);
    assert_eq!(own_figure.plan.items[0].action, "refused");

    // The folder itself: the scan holds nothing under it, so a walk prices
    // it, at most; it has not changed, and its handle plans.
    let plan = clean_plan(&[signed(&cache)], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    let live = blocks(&cache)
        + blocks(&cache.join("blob.bin"))
        + blocks(&cache.join("deeper"))
        + blocks(&cache.join("deeper/more.bin"));
    let item0 = &plan.plan.items[0];
    assert_eq!(
        (item0.allocated_bytes, item0.frees_bytes, item0.frees_kind),
        (live, Some(live), Some("upper_bound"))
    );
    assert!(plan.unmeasured(0));

    // A change inside it is not one the scan could see, so the folder has
    // not changed; the walk counts what is there now.
    fs::write(cache.join("deeper/new.bin"), vec![2u8; 8 * 1024]).unwrap();
    let plan = clean_plan(&[signed(&app)], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    let grown = read + never_read + blocks(&cache.join("deeper/new.bin"));
    assert_eq!(plan.plan.items[0].frees_bytes, Some(grown));
    assert_eq!(plan.plan.items[0].frees_kind, Some("upper_bound"));
    // A change beside it is.
    fs::write(app.join("lib.rs"), b"x").unwrap();
    let plan = clean_plan(&[item(app.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
}

#[test]
fn p5_core_04_a_folder_the_scan_did_not_enter_with_nothing_under_it_changes_no_figure() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("proj");
    fs::create_dir_all(top.join("app/cache")).unwrap();
    fs::write(top.join("app/main.rs"), vec![1u8; 3000]).unwrap();
    let mut arena = Arena::new(Attrs::Basic);
    let opts = WalkOptions {
        excludes: duscope_walk::glob::Set::new(
            [&globset::Glob::new("app/cache").unwrap()],
            duscope_walk::glob::Limits::Shell,
        )
        .unwrap(),
        ..WalkOptions::default()
    };
    walk(&top, &opts, |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let meta = meta(&top);
    let dir = env.tmp_dir().join("index");
    fs::create_dir_all(&dir).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &meta.scan_id)).unwrap();
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = clean_plan(&[signed(&top.join("app"))], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.plan.items[0].frees_kind, Some("exact"));
    assert!(!plan.unmeasured(0));
}

/// The platform's provider, which reads a directory named `auto` as Linux
/// reads an automount point not yet triggered: a mount boundary in the
/// mount around it.
struct Automounts(Box<dyn Provider>);

impl Provider for Automounts {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let start = out.len();
        self.0.read_dir(dir, opts, out, errs)?;
        for entry in &mut out[start..] {
            if entry.name.as_bytes() == b"auto" {
                entry.boundary = Boundary::Mount;
            }
        }
        Ok(())
    }

    fn untriggered_automount(&self, entry: &Entry) -> bool {
        entry.name.as_bytes() == b"auto"
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.0.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.0.root(path, opts)
    }
}

#[test]
fn p5_walk_06_a_folder_holding_a_skipped_automount_point_has_not_changed() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("proj");
    fs::create_dir_all(top.join("app/auto/deeper")).unwrap();
    fs::write(top.join("app/main.rs"), vec![1u8; 3000]).unwrap();
    // What the plan's walk finds under the point, which the scan never
    // read: the point since replaced by a plain directory, or one the walk
    // does not know for one.
    fs::write(top.join("app/auto/blob.bin"), vec![2u8; 40 * 1024]).unwrap();
    fs::write(top.join("app/auto/deeper/more.bin"), vec![2u8; 20 * 1024]).unwrap();
    // Scanned with app/auto listed and not entered, flagged automount.
    let mut arena = Arena::new(Attrs::Basic);
    let opts = WalkOptions::default();
    let automounts = Automounts(duscope_walk::provider(&opts).unwrap());
    walk_with(&automounts, &top, &opts, |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let meta = meta(&top);
    let dir = env.tmp_dir().join("index");
    fs::create_dir_all(&dir).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &meta.scan_id)).unwrap();
    let point = index.lookup([&b"app"[..], b"auto"]).unwrap();
    let flags: u32 = index
        .db()
        .query_row("SELECT flags FROM dirs WHERE id = ?1", [point], |row| {
            row.get(0)
        })
        .unwrap();
    assert_ne!(flags & AUTOMOUNT, 0, "flags {flags}");
    assert!(!index.entered(point));
    let caches = Caches::vendored();
    let q = query(&caches);
    let app = top.join("app");
    let auto = app.join("auto");

    // As a folder holding an excluded directory: what the scan read has not
    // changed, and its handle plans; what the walk found under the point
    // is added to the scan's figures, at most.
    let plan = clean_plan(&[signed(&app)], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    let read = blocks(&app) + blocks(&app.join("main.rs")) + blocks(&auto);
    let never_read = blocks(&auto.join("blob.bin"))
        + blocks(&auto.join("deeper"))
        + blocks(&auto.join("deeper/more.bin"));
    let item0 = &plan.plan.items[0];
    assert_eq!(
        (item0.allocated_bytes, item0.frees_bytes, item0.frees_kind),
        (
            read + never_read,
            Some(read + never_read),
            Some("upper_bound")
        )
    );
    assert!(plan.unmeasured(0));
    // A change beside the point is one.
    fs::write(app.join("lib.rs"), b"x").unwrap();
    let plan = clean_plan(&[item(app.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
}

/// `index` with `sql` run on its file: the saved scan as it would have read
/// a tree that has moved on in a way the test cannot make happen.
fn edited(index: Index, sql: &str) -> Index {
    let file = index.file().to_owned();
    drop(index);
    let db = rusqlite::Connection::open(&file).unwrap();
    assert!(db.execute(sql, []).unwrap() > 0, "{sql}");
    drop(db);
    Index::open(&file).unwrap()
}

#[test]
fn p5_core_04_bytes_allocated_since_the_scan_show_though_times_and_size_do_not() {
    // A cloud placeholder that has come back keeps its times and length:
    // only the bytes on disk differ from the row.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let index = edited(
        index,
        "UPDATE files SET allocated = 0 WHERE name = CAST('b.bin' AS BLOB)",
    );
    let caches = Caches::vendored();
    let q = query(&caches);
    let (dir, file) = (root.join("dir"), root.join("dir/b.bin"));
    for path in [&file, &dir] {
        let plan = clean_plan(&[item(path.clone())], &index, &q, Method::Trash).unwrap();
        assert_eq!(plan.changed_count(), 1, "{}", path.display());
        assert_eq!(plan.plan.items[0].frees_kind, Some("upper_bound"));
    }
    let plan = clean_plan(&[item(file.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.plan.items[0].frees_bytes, Some(blocks(&file)));
}

#[test]
fn p5_core_04_a_change_of_a_files_status_alone_shows_in_its_change_time() {
    // The same bytes, length and modification time: its mode changed, which
    // only the change time records.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let (dir, file) = (root.join("dir"), root.join("dir/b.bin"));
    let plan = clean_plan(&[item(file.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    let was = fs::metadata(&file).unwrap().ctime_nsec();
    let mut moved = false;
    for _ in 0..200 {
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        moved = fs::metadata(&file).unwrap().ctime_nsec() != was;
        if moved {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(moved, "the change time did not move");
    for path in [&file, &dir] {
        let plan = clean_plan(&[item(path.clone())], &index, &q, Method::Trash).unwrap();
        assert_eq!(plan.changed_count(), 1, "{}", path.display());
    }
}

#[test]
fn p5_core_04_a_write_with_its_time_restored_is_priced_live() {
    // Sparse when scanned, every block written since, the modification time
    // put back: the same length, the same time, 64 KiB more on disk.
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("sparse");
    let dir = top.join("d");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("s.bin");
    let len = 64 * 1024;
    fs::File::create(&file).unwrap().set_len(len).unwrap();
    let index = scan_of(&env, &top);
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = clean_plan(&[item(dir.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    let scanned = plan.plan.items[0].frees_bytes.unwrap();
    let was = fs::metadata(&file).unwrap().modified().unwrap();
    let mut open = fs::OpenOptions::new().write(true).open(&file).unwrap();
    open.write_all(&vec![8u8; usize::try_from(len).unwrap()])
        .unwrap();
    open.sync_all().unwrap();
    open.set_modified(was).unwrap();
    drop(open);
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), was);
    assert!(blocks(&file) >= len, "{}", blocks(&file));
    for path in [&file, &dir] {
        let plan = clean_plan(&[item(path.clone())], &index, &q, Method::Trash).unwrap();
        assert_eq!(plan.changed_count(), 1, "{}", path.display());
        assert_eq!(plan.plan.items[0].frees_kind, Some("upper_bound"));
        // The file's blocks, and for the folder what it held too (on ext4 a
        // directory has blocks of its own, which the file does not include).
        let floor = if path == &dir { len + scanned } else { len };
        assert!(plan.plan.items[0].frees_bytes.unwrap() >= floor);
    }
}

#[test]
fn p5_core_04_a_links_other_half_gone_is_seen_and_priced_live() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    // The second link lies in dir: dir frees nothing of it, so its figure
    // leaves those bytes out.
    let dir = root.join("dir");
    let again = dir.join("a-again.bin");
    let plan = clean_plan(&[item(dir.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    assert_eq!(plan.plan.items[0].frees_kind, Some("lower_bound"));
    // Its other half gone, deleting dir frees those bytes too.
    fs::remove_file(root.join("a.bin")).unwrap();
    for path in [&dir, &again] {
        let plan = clean_plan(&[item(path.clone())], &index, &q, Method::Trash).unwrap();
        assert_eq!(plan.changed_count(), 1, "{}", path.display());
        assert_eq!(plan.plan.items[0].frees_kind, Some("upper_bound"));
    }
    let plan = clean_plan(&[item(dir.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(
        plan.plan.items[0].frees_bytes,
        Some(blocks(&dir) + blocks(&again) + blocks(&dir.join("b.bin")))
    );
}

#[test]
fn p5_core_04_a_file_whose_link_count_alone_differs_has_changed() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let index = edited(
        index,
        "UPDATE files SET nlink = 7 WHERE name = CAST('b.bin' AS BLOB)",
    );
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = clean_plan(&[item(root.join("dir/b.bin"))], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
}

#[test]
fn p5_core_04_a_changed_file_with_other_links_frees_its_bytes_at_most_once() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let (a, again) = (root.join("a.bin"), root.join("dir/a-again.bin"));
    grow(&a, 40 * 1024);
    // Alone: its other link may keep the bytes, so at most its bytes, and
    // never nothing.
    let plan = clean_plan(&[item(a.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
    let item0 = &plan.plan.items[0];
    assert_eq!(
        (item0.frees_bytes, item0.frees_kind),
        (Some(blocks(&a)), Some("upper_bound"))
    );
    // Both links in the plan: deleting them frees the bytes, once.
    let plan = clean_plan(
        &[item(a.clone()), item(again.clone())],
        &index,
        &q,
        Method::Trash,
    )
    .unwrap();
    assert_eq!(plan.changed_count(), 2);
    assert_eq!(plan.plan.total_frees_bytes, blocks(&a));
    assert!(plan.meets(blocks(&a)));
    assert!(!plan.meets(0));
    assert_eq!(plan.plan.items[1].frees_kind, Some("upper_bound"));
}

/// Takes all permissions from a directory until dropped, so the test's
/// tree can be removed; `None` as root, whom no mode stops.
struct Unreadable(PathBuf);

impl Unreadable {
    fn new(path: &Path) -> Option<Unreadable> {
        if duscope_walk::effective_uid() == 0 {
            return None;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        Some(Unreadable(path.to_owned()))
    }
}

impl Drop for Unreadable {
    fn drop(&mut self) {
        fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn p5_core_04_a_directory_a_walk_cannot_read_has_no_figure() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let dir = root.join("dir");
    let secret = dir.join("secret");
    // Made since the scan: the plan cannot see what is under it.
    let made = root.join("made");
    fs::create_dir(&made).unwrap();
    fs::create_dir(made.join("secret")).unwrap();
    fs::write(made.join("secret/big.bin"), vec![3u8; 64 * 1024]).unwrap();
    let Some(_made) = Unreadable::new(&made.join("secret")) else {
        return;
    };
    let plan = clean_plan(&[item(made.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.unread_count(), 1);
    assert_eq!(plan.changed_count(), 0);
    let item0 = &plan.plan.items[0];
    assert_eq!((item0.frees_bytes, item0.frees_kind), (None, None));
    assert_eq!(item0.action, "trash");
    // No figure is met, not even the one that the total reads as.
    assert!(!plan.meets(0));
    assert!(!plan.meets(plan.plan.total_frees_bytes));
    let mut held = clean_plan(&[item(made)], &index, &q, Method::Trash).unwrap();
    held.refuse_unexpected(&[0]);
    assert_eq!(held.plan.items[0].action, "refused");

    // A folder read at the scan, one under it unreadable now: it differs
    // from its rows, and the bytes the walk could not reach are not known.
    fs::create_dir(&secret).unwrap();
    fs::write(secret.join("big.bin"), vec![3u8; 64 * 1024]).unwrap();
    let Some(_secret) = Unreadable::new(&secret) else {
        return;
    };
    let plan = clean_plan(&[item(dir)], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
    assert_eq!(plan.unread_count(), 1);
    assert_eq!(plan.plan.items[0].frees_bytes, None);
    assert_eq!(plan.plan.items[0].frees_kind, None);
    assert!(!plan.meets(plan.plan.total_frees_bytes));
}

#[test]
fn p5_core_04_a_folder_listed_but_not_searchable_has_no_figure() {
    // Its names can be read and its entries cannot: what they hold is no
    // more known than under a folder that cannot be opened.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    if duscope_walk::effective_uid() == 0 {
        return;
    }
    let caches = Caches::vendored();
    let q = query(&caches);
    let made = root.join("made");
    let listed = made.join("listed");
    fs::create_dir_all(&listed).unwrap();
    fs::write(listed.join("big.bin"), vec![3u8; 64 * 1024]).unwrap();
    fs::set_permissions(&listed, fs::Permissions::from_mode(0o444)).unwrap();
    let plan = clean_plan(&[item(made)], &index, &q, Method::Trash).unwrap();
    fs::set_permissions(&listed, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(plan.unread_count(), 1);
    assert_eq!(plan.plan.items[0].frees_bytes, None);
}

#[test]
fn p5_core_04_a_folder_unreadable_at_the_scan_and_still_has_no_figure() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("proj");
    let secret = top.join("app/secret");
    fs::create_dir_all(&secret).unwrap();
    fs::write(top.join("app/main.rs"), vec![1u8; 3000]).unwrap();
    fs::write(secret.join("big.bin"), vec![2u8; 64 * 1024]).unwrap();
    let Some(_secret) = Unreadable::new(&secret) else {
        return;
    };
    let index = scan_of(&env, &top);
    let caches = Caches::vendored();
    let q = query(&caches);
    // Nothing has changed, so nothing warns of it and a handle plans; what
    // is under the folder has never been read, so no figure holds.
    let plan = clean_plan(&[signed(&top.join("app"))], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    assert_eq!(plan.unread_count(), 1);
    assert_eq!(plan.plan.items[0].frees_bytes, None);
    assert!(plan.unmeasured(0));
    assert!(!plan.meets(plan.plan.total_frees_bytes));
}

#[test]
fn p5_core_04_a_plan_given_up_on_never_reads_as_made() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let stop = Arc::new(AtomicBool::new(true));
    let made = super::clean_plan_until(&[item(root.join("dir"))], &index, &q, Method::Trash, &stop);
    assert!(matches!(made, Err(CoreError::PlanStopped)), "{made:?}");
}

#[test]
fn p5_core_04_a_walk_keeps_only_the_paths_that_can_still_match() {
    use std::collections::HashSet;
    use std::sync::Arc;
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("wide");
    // One folder the scan did not enter, two deep, with folders in it, and
    // many folders beside it that lead to none.
    for i in 0..10 {
        fs::create_dir_all(root.join(format!("x/excluded/in{i}"))).unwrap();
    }
    for i in 0..300 {
        fs::create_dir_all(root.join(format!("s{i:03}/t"))).unwrap();
    }
    fs::write(root.join("x/excluded/in0/blob"), vec![1u8; 8192]).unwrap();
    let unentered = HashSet::from([b"x/excluded".to_vec()]);
    let walk = super::walked(&root, &unentered, &Arc::default(), None);
    assert!(!walk.failed);
    // What lies under it is left out of the tally, and counted apart.
    assert_eq!(walk.tally.dirs, 1 + 2 + 600);
    assert_eq!(walk.tally.files, 0);
    assert!(walk.unentered >= 8192, "{walk:?}");
    // Kept at once: the paths that lead to it and the folders under it
    // being read, not a path for every folder the walk met.
    assert!(walk.kept_peak <= 16, "{walk:?}");
}

/// A disk image a test attached at its mount point, detached when dropped.
#[cfg(target_os = "macos")]
struct Attached<'a>(&'a TestEnv, PathBuf);

#[cfg(target_os = "macos")]
impl Drop for Attached<'_> {
    fn drop(&mut self) {
        let _ = self
            .0
            .command("hdiutil")
            .args(["detach", "-force"])
            .arg(&self.1)
            .output();
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_core_04_macos_a_change_under_a_future_change_time_is_seen() {
    use std::time::SystemTime;
    let env = TestEnv::new();
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    // FAT has no change time of its own: macOS gives its modification time,
    // which a program sets, so an entry's change time can lie in the future.
    let work = fs::canonicalize(env.tmp_dir()).unwrap().join("fat");
    let mount = work.join("mnt");
    fs::create_dir_all(&mount).unwrap();
    let image = work.join("fat.dmg");
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"8m",
        &"-fs",
        &"MS-DOS",
        &"-volname",
        &"DUSCOPE",
        &image,
    ]);
    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
    let attached = Attached(&env, mount.clone());
    let dir = mount.join("d");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("future.bin"), vec![1u8; 100]).unwrap();
    fs::write(dir.join("changed.bin"), vec![2u8; 100]).unwrap();
    let future = SystemTime::UNIX_EPOCH + Duration::from_secs(4_070_908_800); // 2099
    fs::File::options()
        .write(true)
        .open(dir.join("future.bin"))
        .unwrap()
        .set_modified(future)
        .unwrap();
    let ctime = fs::metadata(dir.join("future.bin")).unwrap().ctime();
    assert!(
        ctime > 4_000_000_000,
        "the change time is not the future one: {ctime}"
    );
    let index = scan_of(&env, &mount);
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = clean_plan(&[item(dir.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 0);
    // Rewritten in place at its own length, past FAT's two seconds: its
    // change time moves, and stays below the newest under the folder.
    std::thread::sleep(Duration::from_millis(2200));
    fs::File::options()
        .write(true)
        .open(dir.join("changed.bin"))
        .unwrap()
        .write_all(&[3u8; 100])
        .unwrap();
    let plan = clean_plan(&[item(dir.clone())], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
    assert_eq!(plan.plan.items[0].frees_kind, Some("upper_bound"));
    drop(plan);
    drop(index);
    // Detached as the test environment retries it; the guard then finds
    // nothing there.
    env.hdiutil(&[&"detach", &mount]);
    drop(attached);
}

thread_local! {
    /// What a test does to the tree once the plan has read its first item,
    /// before it reads the directories above it, the items after it, and
    /// measures them.
    pub(super) static AFTER_READ: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// What a test does once the plan has measured every item, after its
    /// last check of the stop and before it reads what they free.
    pub(super) static BEFORE_FREES: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[test]
fn p5_sec_07_a_bound_plan_measures_the_item_it_read_whatever_its_path_leads_to_after() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    // `sub/fresh`, made since the scan, so the plan walks it; and outside
    // the tree, `elsewhere/sub/fresh`, far larger.
    let fresh = root.join("dir/fresh");
    fs::create_dir_all(&fresh).unwrap();
    fs::write(fresh.join("small.bin"), vec![1u8; 3000]).unwrap();
    let walked = blocks(&fresh) + blocks(&fresh.join("small.bin"));
    let elsewhere = env.tmp_dir().canonicalize().unwrap().join("elsewhere/dir");
    fs::create_dir_all(elsewhere.join("fresh")).unwrap();
    fs::write(elsewhere.join("fresh/big.bin"), vec![2u8; 777_777]).unwrap();
    let item = CleanItem {
        path: fresh.clone(),
        handle: Some({
            let meta = fs::symlink_metadata(&fresh).unwrap();
            (meta.dev(), meta.ino())
        }),
    };
    // Once the item is read, `dir` is swapped for a link to `elsewhere`.
    let swap = {
        let (dir, elsewhere) = (root.join("dir"), elsewhere.clone());
        move || {
            fs::rename(&dir, dir.with_extension("d")).unwrap();
            symlink(&elsewhere, &dir).unwrap();
        }
    };
    AFTER_READ.with(|hook| *hook.borrow_mut() = Some(Box::new(swap)));
    let plan = crate::live::checked(|| clean_plan(&[item], &index, &q, Method::Trash)).unwrap();
    assert_eq!(
        plan.plan.items[0].allocated_bytes, walked,
        "{:?}",
        plan.plan
    );
    assert_eq!(plan.plan.items[0].frees_bytes, Some(walked));
    // From a shell, a plan follows the link no more than a bound one
    // (P5-SEC-10).
    let item = CleanItem {
        path: fresh.clone(),
        handle: None,
    };
    let plan = clean_plan(&[item], &index, &q, Method::Trash);
    assert!(matches!(plan, Err(CoreError::PathChanged(_))), "{plan:?}");
}

#[test]
fn p5_sec_07_a_bound_plan_refuses_an_item_with_a_link_on_its_path() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let elsewhere = env.tmp_dir().canonicalize().unwrap().join("elsewhere");
    fs::create_dir_all(elsewhere.join("b")).unwrap();
    symlink(&elsewhere, root.join("via")).unwrap();
    let item = CleanItem {
        path: root.join("via/b"),
        handle: None,
    };
    let planned = crate::live::checked(|| clean_plan(&[item], &index, &q, Method::Trash));
    assert!(
        matches!(planned, Err(CoreError::PathChanged(_))),
        "{planned:?}"
    );
}

#[test]
fn p5_sec_07_a_bound_plan_prices_a_new_file_from_the_entry_it_read() {
    // A file made since the scan, its directory swapped
    // for a link once the plan has read it; outside, a far larger file of
    // the same name.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let fresh = root.join("dir/fresh.bin");
    fs::write(&fresh, vec![1u8; 3000]).unwrap();
    let inside = blocks(&fresh);
    let elsewhere = env.tmp_dir().canonicalize().unwrap().join("elsewhere/dir");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("fresh.bin"), vec![2u8; 777_777]).unwrap();
    let item = CleanItem {
        path: fresh.clone(),
        handle: Some({
            let meta = fs::symlink_metadata(&fresh).unwrap();
            (meta.dev(), meta.ino())
        }),
    };
    let swap = {
        let (dir, elsewhere) = (root.join("dir"), elsewhere.clone());
        move || {
            fs::rename(&dir, dir.with_extension("d")).unwrap();
            symlink(&elsewhere, &dir).unwrap();
        }
    };
    AFTER_READ.with(|hook| *hook.borrow_mut() = Some(Box::new(swap)));
    let plan = crate::live::checked(|| clean_plan(&[item], &index, &q, Method::Trash)).unwrap();
    assert_eq!(
        plan.plan.items[0].allocated_bytes, inside,
        "{:?}",
        plan.plan
    );
    assert_eq!(plan.plan.items[0].frees_bytes, Some(inside));
}

/// What a plan says of its one item: its action, reason, bytes and kind.
fn verdict(plan: &super::Plan) -> (&'static str, Option<&'static str>, u64, Option<u64>) {
    let item = &plan.plan.items[0];
    (
        item.action,
        item.reason,
        item.allocated_bytes,
        item.frees_bytes,
    )
}

#[test]
fn p5_sec_07_a_bound_plan_judges_the_item_it_read_whatever_its_path_leads_to_after() {
    // `dir/bin`, made since the scan; once the plan has read it, `dir` or
    // the item itself is swapped for a link to somewhere else: another
    // volume (`/dev`, and where there is one `/proc`, another mount on
    // Linux), the read-only system volume on macOS (`/usr`, which holds
    // `bin`), a directory on the item's volume holding `bin`, and a path
    // that does not exist. The plan's item is judged as unswapped: by what
    // it read, not by where its path leads after.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let dir = root.join("dir");
    let fresh = dir.join("bin");
    fs::create_dir_all(&fresh).unwrap();
    fs::write(fresh.join("small.bin"), vec![1u8; 3000]).unwrap();
    let elsewhere = env.tmp_dir().canonicalize().unwrap().join("elsewhere");
    fs::create_dir_all(elsewhere.join("bin")).unwrap();
    fs::write(elsewhere.join("bin/big.bin"), vec![2u8; 777_777]).unwrap();
    let handle = {
        let meta = fs::symlink_metadata(&fresh).unwrap();
        Some((meta.dev(), meta.ino()))
    };
    let plan = || {
        let item = CleanItem {
            path: fresh.clone(),
            handle,
        };
        crate::live::checked(|| clean_plan(&[item], &index, &q, Method::Trash)).unwrap()
    };
    let unswapped = plan();
    assert_eq!(unswapped.plan.items[0].reason, None, "{:?}", unswapped.plan);
    let expected = verdict(&unswapped);
    let missing = env.tmp_dir().join("nothing-here");
    let mut targets = vec![
        (dir.clone(), PathBuf::from("/dev")),
        (dir.clone(), PathBuf::from("/usr")),
        (dir.clone(), elsewhere.clone()),
        (dir.clone(), missing.clone()),
        (fresh.clone(), PathBuf::from("/usr/bin/true")),
        (fresh.clone(), PathBuf::from("/dev/null")),
        (fresh.clone(), missing),
    ];
    if Path::new("/proc/self").exists() {
        targets.push((dir.clone(), PathBuf::from("/proc")));
    }
    for (swapped, to) in targets {
        let swap = {
            let (swapped, to) = (swapped.clone(), to.clone());
            move || {
                fs::rename(&swapped, swapped.with_extension("d")).unwrap();
                symlink(&to, &swapped).unwrap();
            }
        };
        AFTER_READ.with(|hook| *hook.borrow_mut() = Some(Box::new(swap)));
        let planned = plan();
        fs::remove_file(&swapped).unwrap();
        fs::rename(swapped.with_extension("d"), &swapped).unwrap();
        assert_eq!(
            verdict(&planned),
            expected,
            "{} -> {}: {:?}",
            swapped.display(),
            to.display(),
            planned.plan
        );
    }
}

/// Exchanges the entries at its first two arguments, in one system call
/// each time (`renamex_np`'s `RENAME_SWAP` on macOS, `renameat2`'s
/// `RENAME_EXCHANGE` on Linux), until a file at its third exists; then
/// leaves them as they began.
const EXCHANGER: &str = r#"
import ctypes, os, sys
a, b, stop = (p.encode() for p in sys.argv[1:4])
if sys.platform == "darwin":
    libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    exchange = lambda: libc.renamex_np(a, b, 0x2)
else:
    libc = ctypes.CDLL(None, use_errno=True)
    exchange = lambda: libc.renameat2(-100, a, -100, b, 0x2)
n = 0
while n % 2 or not os.path.exists(stop):
    if exchange() != 0:
        sys.exit(os.strerror(ctypes.get_errno()))
    n += 1
"#;

#[test]
#[ignore = "a race loop, run by hand"]
fn p5_sec_07_stress_no_plan_differs_with_where_its_path_leads() {
    // The race: `dir` and a link to somewhere outside the
    // tree exchanged in one system call, as fast as the system does it,
    // while bound plans of `dir/fresh` run. With the exchange `dir` is
    // always there, a directory or the link, so a plan can only be made or
    // find the link on its way (`path_changed`); anything else (an item that
    // does not exist, not the one its handle names, a mount point, a
    // read-only volume) would be read from where the link leads. Run with
    //
    //   cargo test --release -p duscope-core --lib p5_sec_07_stress -- --ignored --nocapture
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let dir = root.join("dir");
    let fresh = dir.join("fresh");
    fs::create_dir_all(&fresh).unwrap();
    let handle = {
        let meta = fs::symlink_metadata(&fresh).unwrap();
        Some((meta.dev(), meta.ino()))
    };
    let base = env.tmp_dir().canonicalize().unwrap();
    let holding = base.join("holding");
    fs::create_dir_all(holding.join("fresh")).unwrap();
    let empty = base.join("empty");
    fs::create_dir_all(&empty).unwrap();
    let mut targets = vec![
        ("an outside directory holding fresh", holding),
        ("an outside directory without it", empty),
        ("a path that does not exist", base.join("nothing-here")),
        ("/dev, another volume", PathBuf::from("/dev")),
    ];
    if Path::new("/proc/self").exists() {
        targets.push(("/proc, another mount", PathBuf::from("/proc")));
    }
    let rounds = 3000;
    let mut odd = Vec::new();
    for (what, to) in targets {
        let link = root.join("lnk");
        symlink(&to, &link).unwrap();
        let stop = base.join("stop");
        let mut exchanger = env
            .command("/usr/bin/python3")
            .args(["-I", "-c", EXCHANGER])
            .arg(&dir)
            .arg(&link)
            .arg(&stop)
            .spawn()
            .unwrap();
        let mut tally = std::collections::BTreeMap::<String, usize>::new();
        for _ in 0..rounds {
            let item = CleanItem {
                path: fresh.clone(),
                handle,
            };
            let planned = crate::live::checked(|| clean_plan(&[item], &index, &q, Method::Trash));
            let kind = match planned {
                Ok(plan) => format!(
                    "ok action={} reason={:?}",
                    plan.plan.items[0].action, plan.plan.items[0].reason
                ),
                Err(CoreError::PathChanged(m)) if m.contains("no longer the path it was") => {
                    "path_changed: a link on the way".to_owned()
                }
                Err(other) => format!("other: {other}"),
            };
            *tally.entry(kind).or_default() += 1;
        }
        fs::write(&stop, b"").unwrap();
        let status = exchanger.wait().unwrap();
        fs::remove_file(&stop).unwrap();
        fs::remove_file(&link).unwrap();
        assert!(status.success(), "the exchanger failed");
        assert!(fs::symlink_metadata(&dir).unwrap().is_dir());
        eprintln!("{what}: {rounds} plans");
        for (kind, count) in &tally {
            eprintln!("  {count:6}  {kind}");
            if kind != "ok action=trash reason=None" && kind != "path_changed: a link on the way" {
                odd.push(format!("{what}: {count} {kind}"));
            }
        }
    }
    assert!(
        odd.is_empty(),
        "plans that read where the link leads: {odd:#?}"
    );
}

#[test]
fn p5_sec_07_a_bound_plan_of_deep_items_in_three_branches_opens_each_level_a_few_times() {
    // Three files in distinct branches, each about 2,000 levels down: more
    // directories than a call keeps under the process's limit.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let levels = (crate::live::MAX_PATH_BYTES - root.as_os_str().len() - "/b0/x/f".len()) / 2 - 2;
    let branches: Vec<Deep> = (0..3)
        .map(|b| Deep::new(&root.join(format!("b{b}")), levels, "x"))
        .collect();
    let items: Vec<CleanItem> = branches
        .iter()
        .map(|deep| item(deep.leaf.join("f")))
        .collect();
    let (plan, opened, reads) = crate::live::checked(|| {
        assert!(bound() < 3 * levels, "the call keeps {}", bound());
        counted(|| clean_plan(&items, &index, &q, Method::Trash))
    });
    let plan = plan.unwrap();
    assert_eq!(plan.plan.items.len(), 3);
    // A call that lets what it keeps go when it holds all it may opens each
    // level a few times. One that keeps the first it opens for good opens
    // the levels below what it kept again for every read past them: about
    // levels² / 2 for each of the third branch's reads of its levels.
    eprintln!("3 x {levels} levels: {reads} reads, {opened} directories opened");
    assert!(
        opened < 3 * levels * 8,
        "{opened} directories opened in {reads} reads of 3 x {levels} levels"
    );
}

/// Leaves a directory only to be searched (mode 0111) until dropped; `None`
/// as root, whom no mode stops.
struct SearchOnly(PathBuf);

impl SearchOnly {
    fn new(path: &Path) -> Option<SearchOnly> {
        if duscope_walk::effective_uid() == 0 {
            return None;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o111)).unwrap();
        Some(SearchOnly(path.to_owned()))
    }
}

impl Drop for SearchOnly {
    fn drop(&mut self) {
        fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn p5_sec_07_a_bound_plan_says_why_it_cannot_hold_a_directory() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let dir = root.join("dir");
    let Some(_search_only) = SearchOnly::new(&dir) else {
        return;
    };
    // The call may search `dir`, so it reads the entry, but not list it,
    // so it cannot hold it: refused as the system refused it, not as an
    // entry replaced.
    let planned =
        crate::live::checked(|| clean_plan(&[item(dir.clone())], &index, &q, Method::Trash));
    match planned {
        Err(CoreError::PlanHold { path, source }) => {
            assert_eq!(path, dir.display().to_string());
            assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
        }
        other => panic!("{other:?}"),
    }
    // From a shell the plan cannot list it either, so it has no figure.
    let plan = clean_plan(&[item(dir)], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.unread_count(), 1);
}

#[test]
fn p5_sec_07_a_bound_plan_holds_its_directories_within_the_calls_share() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let made: Vec<CleanItem> = (0..100)
        .map(|n| {
            let dir = root.join(format!("made-{n}"));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("f"), b"f").unwrap();
            item(dir)
        })
        .collect();
    // A call that keeps 16 holds 4 directories, 8 descriptors, at most:
    // a fifth is refused, saying so. Once a plan ends, what it held no
    // longer counts.
    {
        let _limit = Limit::set(16);
        crate::live::checked(|| {
            for _ in 0..2 {
                let plan = clean_plan(&made[..4], &index, &q, Method::Trash).unwrap();
                assert_eq!(plan.plan.items.len(), 4);
            }
            match clean_plan(&made[..5], &index, &q, Method::Trash) {
                Err(CoreError::PlanHold { path, source }) => {
                    assert_eq!(path, made[4].path.display().to_string());
                    assert_eq!(source.kind(), io::ErrorKind::Other);
                    assert!(
                        source.to_string().contains("holds 4 directories"),
                        "{source}"
                    );
                }
                other => panic!("{other:?}"),
            }
        });
    }
    // Under the process's limit, the most items a tool call names fit.
    let plan = crate::live::checked(|| {
        assert!(bound() >= 4 * made.len(), "the call keeps {}", bound());
        clean_plan(&made, &index, &q, Method::Trash)
    })
    .unwrap();
    assert_eq!(plan.plan.items.len(), 100);
}

#[test]
fn p5_sec_07_a_bound_plan_counts_its_held_directories_when_it_holds_them() {
    // Sibling directory items under a parent the call keeps: each item's
    // read finds every directory on its way kept, so no keep runs between
    // its holds. The call keeps the parent's whole chain, one short of its
    // share, so the first hold alone takes it past.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let mut parent = root.join("p");
    while parent.components().count() < 15 {
        parent.push("p");
    }
    fs::create_dir_all(&parent).unwrap();
    let made: Vec<CleanItem> = (0..4)
        .map(|n| {
            let dir = parent.join(format!("made-{n}"));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("f"), b"f").unwrap();
            item(dir)
        })
        .collect();
    let limit = parent.components().count() + 1;
    let _limit = Limit::set(limit);
    crate::live::tests::IN_USE.set(0);
    let plan = crate::live::checked(|| clean_plan(&made, &index, &q, Method::Trash)).unwrap();
    assert_eq!(plan.plan.items.len(), 4);
    // At each keep and each hold, the directories kept and two for each
    // directory held stay within the share.
    let in_use = crate::live::tests::IN_USE.get();
    assert!(in_use <= limit, "in use {in_use}, share {limit}");
    assert!(in_use > limit - 2, "in use {in_use}, share {limit}");
}

#[test]
fn p5_sec_07_a_bound_plan_reads_the_directories_above_an_item_through_its_descent() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    // A, `x/a`, a file, and B, `y`, a directory holding an `a` of its own,
    // both made since the scan.
    let (x, y) = (root.join("x"), root.join("y"));
    for dir in [&x, &y] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("a"), b"a").unwrap();
    }
    let items = [item(x.join("a")), item(y.clone())];
    // Once A is read, `x` is swapped for a link to B.
    let swap = {
        let (x, y) = (x.clone(), y.clone());
        move || {
            fs::rename(&x, x.with_extension("d")).unwrap();
            symlink(&y, &x).unwrap();
        }
    };
    AFTER_READ.with(|hook| *hook.borrow_mut() = Some(Box::new(swap)));
    // Bound, the directories above A are read through the descent that read
    // it, where `x` is the link itself: A does not lie inside B, as it did
    // not when it was read.
    let plan = crate::live::checked(|| clean_plan(&items, &index, &q, Method::Trash)).unwrap();
    assert_eq!(plan.plan.items.len(), 2);
    assert_eq!(plan.plan.items[0].path, x.join("a").to_str().unwrap());
    // From a shell, `x` is followed no more (P5-SEC-10).
    let plan = clean_plan(&items, &index, &q, Method::Trash);
    assert!(matches!(plan, Err(CoreError::PathChanged(_))), "{plan:?}");
}

#[test]
fn p5_sec_10_a_plan_from_a_shell_follows_no_link_on_the_way_to_an_item() {
    // `dir` swapped for a link once the item's path was resolved, before the
    // plan reads it: the plan never takes the identity of what is there.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let dir = root.join("dir");
    fs::create_dir_all(dir.join("fresh")).unwrap();
    fs::write(dir.join("fresh/f"), b"f").unwrap();
    fs::write(dir.join("f"), b"f").unwrap();
    let elsewhere = env.tmp_dir().canonicalize().unwrap().join("elsewhere");
    fs::create_dir_all(elsewhere.join("fresh")).unwrap();
    fs::write(elsewhere.join("fresh/f"), b"other").unwrap();
    // Another hard link of the planned file at the same name.
    fs::hard_link(dir.join("f"), elsewhere.join("f")).unwrap();
    fs::rename(&dir, dir.with_extension("away")).unwrap();
    symlink(&elsewhere, &dir).unwrap();
    for name in ["fresh", "f", "fresh/f"] {
        for method in [Method::Trash, Method::Permanent] {
            match clean_plan(&[item(dir.join(name))], &index, &q, method) {
                Err(CoreError::PathChanged(message)) => {
                    assert!(message.contains("a symbolic link"), "{message}");
                }
                other => panic!("{name}: {other:?}"),
            }
        }
    }
    // The link itself is an item as before: refused, as a link.
    let plan = clean_plan(&[item(dir)], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.plan.items[0].reason, Some("symlink"));
}

#[test]
fn p5_sec_10_a_plan_from_a_shell_measures_the_items_it_read() {
    // Once the plan has read its items, the directory of both is swapped for
    // a link to somewhere else, with far larger ones of the same names.
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let dir = root.join("dir");
    let elsewhere = env.tmp_dir().canonicalize().unwrap().join("elsewhere");
    for (at, bytes) in [(&dir, 3000), (&elsewhere, 777_777)] {
        fs::create_dir_all(at.join("fresh")).unwrap();
        fs::write(at.join("fresh/f"), vec![1u8; bytes]).unwrap();
        fs::write(at.join("f"), vec![1u8; bytes]).unwrap();
    }
    let items = [item(dir.join("fresh")), item(dir.join("f"))];
    let expected = [
        blocks(&dir.join("fresh")) + blocks(&dir.join("fresh/f")),
        blocks(&dir.join("f")),
    ];
    let swap = {
        let (dir, elsewhere) = (dir.clone(), elsewhere.clone());
        move || {
            fs::rename(&dir, dir.with_extension("away")).unwrap();
            symlink(&elsewhere, &dir).unwrap();
        }
    };
    AFTER_READ.with(|hook| *hook.borrow_mut() = Some(Box::new(swap)));
    let plan = clean_plan(&items, &index, &q, Method::Trash).unwrap();
    let measured: Vec<u64> = plan.plan.items.iter().map(|i| i.allocated_bytes).collect();
    assert_eq!(measured, expected, "{:?}", plan.plan);
}

#[test]
fn p5_sec_10_a_directory_replaced_after_a_plan_from_a_shell_read_it_fails_the_plan() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let fresh = root.join("fresh");
    fs::create_dir(&fresh).unwrap();
    let replace = {
        let fresh = fresh.clone();
        move || {
            fs::rename(&fresh, fresh.with_extension("away")).unwrap();
            fs::create_dir(&fresh).unwrap();
        }
    };
    AFTER_READ.with(|hook| *hook.borrow_mut() = Some(Box::new(replace)));
    match clean_plan(&[item(fresh)], &index, &q, Method::Trash) {
        Err(CoreError::PathChanged(message)) => {
            assert!(message.contains("while it was being planned"), "{message}");
        }
        other => panic!("{other:?}"),
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_a_plan_finds_a_mount_in_the_item_it_read_not_where_its_path_leads() {
    let env = TestEnv::new();
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    // `dir/held`, with a volume mounted under a directory that cannot be
    // read, so that only the mount table tells of it.
    let dir = root.join("dir");
    let mount = dir.join("held/closed/mnt");
    fs::create_dir_all(&mount).unwrap();
    fs::write(dir.join("f"), b"f").unwrap();
    let image = env.tmp_dir().canonicalize().unwrap().join("held.dmg");
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"8m",
        &"-fs",
        &"HFS+",
        &"-volname",
        &"DUSCOPE",
        &image,
    ]);
    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
    let attached = Attached(&env, mount.clone());
    let closed = dir.join("held/closed");
    let mode = |at: &Path, bits| fs::set_permissions(at, fs::Permissions::from_mode(bits)).unwrap();
    mode(&closed, 0o000);
    // Once the plan has read `f`, `dir` leads to an empty namesake.
    let elsewhere = env.tmp_dir().canonicalize().unwrap().join("elsewhere");
    fs::create_dir_all(elsewhere.join("held")).unwrap();
    let away = dir.with_extension("away");
    let swap = {
        let (dir, away) = (dir.clone(), away.clone());
        move || {
            fs::rename(&dir, &away).unwrap();
            symlink(&elsewhere, &dir).unwrap();
        }
    };
    AFTER_READ.with(|hook| *hook.borrow_mut() = Some(Box::new(swap)));
    let items = [item(dir.join("f")), item(dir.join("held"))];
    let plan = clean_plan(&items, &index, &q, Method::Trash);
    // The names as they were: a volume under a renamed one stays busy.
    fs::remove_file(&dir).unwrap();
    fs::rename(&away, &dir).unwrap();
    mode(&closed, 0o755);
    env.hdiutil(&[&"detach", &mount]);
    drop(attached);
    let plan = plan.unwrap();
    let items = &plan.plan.items;
    assert_eq!(items[0].action, "trash", "{items:?}");
    assert_eq!(items[1].reason, Some("mount_point"), "{items:?}");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_the_mount_guard_names_the_item_alone_under_a_tool_call() {
    // The mount point is named where the system says it is now, which may be
    // outside an MCP client's roots: under a tool call, the item alone is.
    let env = TestEnv::new();
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let work = env.tmp_dir().canonicalize().unwrap();
    let dir = work.join("roots/item");
    let mount = dir.join("inner/mnt");
    fs::create_dir_all(&mount).unwrap();
    let image = work.join("inner.dmg");
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"8m",
        &"-fs",
        &"HFS+",
        &"-volname",
        &"DUSCOPE",
        &image,
    ]);
    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
    let attached = Attached(&env, mount.clone());
    let meta = fs::symlink_metadata(&dir).unwrap();
    let ident = (meta.dev(), meta.ino());
    let at_a_shell = no_mount_in(&dir, ident).unwrap_err();
    let in_a_call = crate::live::checked(|| no_mount_in(&dir, ident)).unwrap_err();
    env.hdiutil(&[&"detach", &mount]);
    drop(attached);
    assert_eq!(
        at_a_shell.hint.as_deref(),
        Some(
            format!(
                "Run umount {} first, then duscope clean again",
                mount.display()
            )
            .as_str()
        )
    );
    assert_eq!(
        (in_a_call.code, in_a_call.message.as_str()),
        (
            "refused_path",
            format!(
                "a volume is mounted at {} or in it, and a move to the Trash would take it \
                 along, so it was not moved",
                dir.display()
            )
            .as_str()
        )
    );
    assert_eq!(
        in_a_call.hint.as_deref(),
        Some(
            format!(
                "Run umount on the volume mounted in {} first, then duscope clean again",
                dir.display()
            )
            .as_str()
        )
    );
}

/// P5-CORE-15: a pnpm project's layout, `k` empty files in `store/`, each
/// linked once into `proj/node_modules/`, and its saved scan, with how long
/// making the scan took: walking the tree, rolling it up and writing it.
fn linked_from_a_store(env: &TestEnv, k: usize) -> (PathBuf, Index, Duration) {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    let (store, modules) = (root.join("store"), root.join("proj/node_modules"));
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(&modules).unwrap();
    for i in 0..k {
        let name = format!("f{i:06}");
        fs::File::create(store.join(&name)).unwrap();
        fs::hard_link(store.join(&name), modules.join(&name)).unwrap();
    }
    let started = Instant::now();
    let index = scan_of(env, &root);
    (modules, index, started.elapsed())
}

#[test]
fn p5_core_15_a_plan_of_40000_link_groups_takes_about_what_their_scan_takes() {
    let env = TestEnv::new();
    let (modules, index, scanned) = linked_from_a_store(&env, 40_000);
    let caches = Caches::vendored();
    let q = query(&caches);
    let started = Instant::now();
    let plan = clean_plan(&[item(modules.clone())], &index, &q, Method::Trash).unwrap();
    let planned = started.elapsed();
    let folder = &plan.plan.items[0];
    // Every file's other link lies in the store: the folder frees its own
    // blocks, and at least that.
    assert_eq!(folder.links_outside_subtree, Some(40_000));
    assert_eq!(
        (folder.frees_bytes, folder.frees_kind),
        (Some(blocks(&modules)), Some("lower_bound"))
    );
    // The scan read 80,000 entries and wrote them; the plan reads the
    // folder's 40,000 rows, walks the folder and reads each group's links
    // once. A statement for each group read the whole table of links each
    // time, 40,000 times 40,000 rows: many times the scan.
    assert!(
        planned <= 4 * scanned + Duration::from_secs(1),
        "the plan took {planned:?}, the scan {scanned:?}"
    );
}

#[test]
fn p5_core_15_a_plan_of_40000_clone_groups_takes_about_what_writing_their_scan_takes() {
    let env = TestEnv::new();
    // A folder made by cloning a store, as pnpm does where the volume can
    // clone: 40,000 clone groups, each of a file in d1 and one in d2.
    let files: Vec<Made> = (0..40_000)
        .flat_map(|id| {
            [1, 2].map(|dir| Made {
                dir,
                blocks: 1,
                share: Sharing::Clone(id),
            })
        })
        .collect();
    let started = Instant::now();
    let index = made_scan(&env, &[0, 0], &files);
    let made = started.elapsed();
    let d1 = index.lookup([b"d1".as_slice()]).unwrap();
    let mut planned = vec![row("trash", Some(0), Some("exact"))];
    let started = Instant::now();
    super::plan_frees(&index, &[Some(d1)], &mut planned, &|| false).unwrap();
    let took = started.elapsed();
    assert_eq!(planned[0].frees_kind, Some("lower_bound"));
    // Writing the scan built 80,000 rows and their indexes; the plan reads
    // d1's 40,000 rows and the table of members once. A statement for each
    // group read the whole table of members each time, 40,000 times 80,000
    // rows: many times the write.
    assert!(
        took <= 4 * made + Duration::from_secs(1),
        "the plan took {took:?}, writing the scan {made:?}"
    );
}

/// A file of a made-up saved scan: the directory it lies in (an index into
/// the directories, the root 0), its blocks, and what it shares.
#[derive(Debug, Clone, Copy)]
struct Made {
    dir: u32,
    blocks: u64,
    share: Sharing,
}

/// What a made-up file shares.
#[derive(Debug, Clone, Copy)]
enum Sharing {
    None,
    /// A link of inode `ino`, which has `nlink` links in all.
    Link {
        ino: u64,
        nlink: u32,
    },
    /// A member of clone group `id`.
    Clone(u64),
    /// A link of inode `ino`, which has `nlink` links in all, that is also a
    /// member of clone group `clone`.
    Both {
        ino: u64,
        nlink: u32,
        clone: u64,
    },
}

/// The saved scan of a made-up tree, written in `env`: directory `i + 1`
/// lies in directory `parents[i]` (one before it, the root 0), and each of
/// `files` where it says. The links of one inode must agree on `nlink` and
/// `blocks`, as a scan reads them.
fn made_scan(env: &TestEnv, parents: &[u32], files: &[Made]) -> Index {
    let entry = |name: &str, parent: u32, kind: Kind| Entry {
        name: NameRef::from(name),
        parent: DirId::new(parent),
        dir: None,
        kind,
        apparent: 0,
        allocated: 0,
        mtime_ns: 0,
        ctime_ns: 0,
        nlink: 1,
        dev: 7,
        ino: 0,
        mnt_id: 7,
        share: Share::None,
        boundary: Boundary::None,
        flags: Flags::empty(),
        full: None,
    };
    let mut arena = Arena::new(Attrs::Basic);
    let mut push = |e: Entry| arena.push(ScanEvent::Entry(e)).unwrap();
    push(Entry {
        dir: Some(DirId::ROOT),
        ..entry("made", 0, Kind::Dir)
    });
    for (dir, &parent) in (1..).zip(parents) {
        assert!(parent < dir, "directory {dir} in {parent}");
        push(Entry {
            dir: Some(DirId::new(dir)),
            ..entry(&format!("d{dir}"), parent, Kind::Dir)
        });
    }
    for (i, file) in (0u64..).zip(files) {
        let (nlink, ino, share, flags) = match file.share {
            Sharing::None => (1, 1_000_000 + i, Share::None, Flags::empty()),
            Sharing::Link { ino, nlink } => (nlink, ino, Share::Hardlink, Flags::empty()),
            Sharing::Clone(id) => (
                1,
                1_000_000 + i,
                Share::Clone(id),
                Flags::MAY_SHARE | Flags::SHARES_ALL,
            ),
            Sharing::Both { ino, nlink, clone } => (
                nlink,
                ino,
                Share::Clone(clone),
                Flags::MAY_SHARE | Flags::SHARES_ALL,
            ),
        };
        push(Entry {
            apparent: file.blocks * 4096,
            allocated: file.blocks * 4096,
            nlink,
            ino,
            share,
            flags,
            ..entry(&format!("f{i}"), file.dir, Kind::File)
        });
    }
    let rollup = roll_up(&mut arena);
    let meta = meta(&env.tmp_dir().join("made"));
    let dir = env.tmp_dir().join("index");
    fs::create_dir_all(&dir).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    Index::open(&index_path(&dir, &meta.scan_id)).unwrap()
}

/// A plan's row with the figures [`super::plan_frees`] reads and sets.
fn row(
    action: &'static str,
    frees_bytes: Option<u64>,
    frees_kind: Option<&'static str>,
) -> PlanItem {
    PlanItem {
        path: String::new(),
        path_bytes: Vec::new(),
        name: String::new(),
        name_raw: None,
        kind: "file",
        allocated_bytes: 0,
        frees_bytes,
        frees_kind,
        nlink: None,
        links_outside_subtree: None,
        regenerable_by: None,
        action,
        reason: None,
        outcome: None,
        error: None,
        path_raw: None,
    }
}

/// [`super::plan_frees`] as it was, a statement for each group, each
/// reading its whole table: what the plan must still free.
fn frees_group_by_group(
    index: &Index,
    ids: &[Option<u32>],
    planned: &mut [PlanItem],
) -> Result<(), CoreError> {
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    let moving: Vec<(usize, u32, u32)> = ids
        .iter()
        .zip(planned.iter())
        .enumerate()
        .filter_map(|(i, (id, item))| {
            let id = (*id).filter(|_| item.action != "refused")?;
            Some((i, id, index.node(id).last_id))
        })
        .collect();
    let db = index.db();
    let mut members = db
        .prepare("SELECT link_first, clone_first FROM shared_members WHERE id BETWEEN ?1 AND ?2")
        .map_err(corrupt)?;
    let (mut links_in, mut clones_in) = (BTreeMap::<u32, u64>::new(), BTreeMap::<u32, u64>::new());
    let mut groups: Vec<BTreeSet<u32>> = Vec::with_capacity(moving.len());
    for &(_, first, last) in &moving {
        let mut under = BTreeSet::new();
        let rows = members
            .query_map([first, last], |row| {
                Ok((row.get::<_, Option<u32>>(0)?, row.get::<_, Option<u32>>(1)?))
            })
            .map_err(corrupt)?;
        for row in rows {
            let (link, clone) = row.map_err(corrupt)?;
            if let Some(g) = link {
                *links_in.entry(g).or_default() += 1;
                under.insert(g);
            }
            if let Some(g) = clone {
                *clones_in.entry(g).or_default() += 1;
                under.insert(g);
            }
        }
        groups.push(under);
    }
    let count = |sql: &str, g: u32| -> Result<u64, CoreError> {
        let n: i64 = db.query_row(sql, [g], |row| row.get(0)).map_err(corrupt)?;
        Ok(u64::try_from(n).unwrap_or(0))
    };
    let mut outside = BTreeSet::new();
    for (&g, &n) in &links_in {
        if count(
            "SELECT COALESCE(MAX(nlink), 0) FROM hardlinks WHERE first_id = ?1",
            g,
        )? > n
        {
            outside.insert(g);
        }
    }
    for (&g, &n) in &clones_in {
        if count(
            "SELECT COUNT(*) FROM shared_members WHERE clone_first = ?1",
            g,
        )? > n
        {
            outside.insert(g);
        }
    }
    for (&(i, first, last), under) in moving.iter().zip(&groups) {
        let item = &mut planned[i];
        if item.frees_bytes.is_none() {
            continue;
        }
        let node = index.node(first);
        let total = if node.is_dir() || node.charged {
            node.allocated
        } else {
            0
        };
        let kept: u64 = under
            .iter()
            .filter(|&&g| outside.contains(&g) && (first..=last).contains(&g))
            .map(|&g| index.node(g).allocated)
            .sum();
        item.frees_bytes = Some(total.saturating_sub(kept));
        item.frees_kind = Some(if item.frees_kind == Some("upper_bound") {
            "upper_bound"
        } else if under.iter().any(|g| outside.contains(g)) {
            "lower_bound"
        } else {
            "exact"
        });
    }
    Ok(())
}

/// A generated file: its directory, what it shares (nothing, a link of one
/// of six inodes, the last two of which are also members of a clone group,
/// or a member of one of three clone groups) and its blocks.
fn made_file() -> impl Strategy<Value = (u8, u8, u8, u8)> {
    (any::<u8>(), 0u8..4, any::<u8>(), 0u8..4)
}

/// A generated item: which entry, whether it is refused, its figure and
/// kind as the plan had them, and whether the scan prices it.
fn made_item() -> impl Strategy<Value = (u16, bool, Option<u16>, u8, bool)> {
    (
        any::<u16>(),
        prop::bool::weighted(0.2),
        prop::option::weighted(0.8, any::<u16>()),
        0u8..4,
        prop::bool::weighted(0.8),
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn p5_core_15_a_plan_frees_what_a_statement_for_each_group_found(
        parents in prop::collection::vec(any::<u8>(), 0..6),
        files in prop::collection::vec(made_file(), 1..40),
        items in prop::collection::vec(made_item(), 1..6),
    ) {
        let env = TestEnv::new();
        let parents: Vec<u32> = (1..)
            .zip(&parents)
            .map(|(dir, &p)| u32::from(p) % dir)
            .collect();
        let dirs = u32::try_from(parents.len()).unwrap() + 1;
        // Each inode's links, and one link outside the scan for odd ones.
        let mut sites = [0u32; 6];
        for &(_, share, group, _) in &files {
            if share == 1 || share == 2 {
                sites[usize::from(group % 6)] += 1;
            }
        }
        let files: Vec<Made> = files
            .iter()
            .map(|&(dir, share, group, blocks)| {
                let ino = u64::from(group % 6);
                let nlink = (sites[usize::try_from(ino).unwrap()] + u32::from(ino % 2 == 1)).max(2);
                let share = match share {
                    0 => Sharing::None,
                    3 => Sharing::Clone(500 + u64::from(group % 3)),
                    // An inode's links are all members of its clone group.
                    _ if ino >= 4 => Sharing::Both { ino: 100 + ino, nlink, clone: 500 + ino % 3 },
                    _ => Sharing::Link { ino: 100 + ino, nlink },
                };
                let blocks = match share {
                    Sharing::Link { .. } | Sharing::Both { .. } => ino + 1,
                    _ => u64::from(blocks),
                };
                Made { dir: u32::from(dir) % dirs, blocks, share }
            })
            .collect();
        let index = made_scan(&env, &parents, &files);
        // Items never overlap: the plan refuses one inside another first.
        let mut taken: Vec<(u32, u32)> = Vec::new();
        let (mut ids, mut planned) = (Vec::new(), Vec::new());
        for &(at, refused, frees, kind, priced) in &items {
            let id = u32::from(at) % index.len();
            let last = index.node(id).last_id;
            if taken.iter().any(|&(first, end)| id <= end && first <= last) {
                continue;
            }
            taken.push((id, last));
            ids.push(priced.then_some(id));
            let kind = [None, Some("exact"), Some("lower_bound"), Some("upper_bound")]
                [usize::from(kind)];
            planned.push(row(
                if refused { "refused" } else { "trash" },
                frees.map(u64::from),
                kind,
            ));
        }
        let mut by_group = planned.clone();
        frees_group_by_group(&index, &ids, &mut by_group).unwrap();
        super::plan_frees(&index, &ids, &mut planned, &|| false).unwrap();
        prop_assert_eq!(planned, by_group);
    }
}

#[test]
fn p5_core_15_a_plan_stopped_mid_way_stops_at_the_next_row_or_group() {
    let env = TestEnv::new();
    // In d1, 2,000 inodes each with its other link outside the scan, and
    // 500 clone groups of two; in d2, a link of each of 100 inodes of d1.
    let mut files = Vec::new();
    for ino in 0..2_000 {
        files.push(Made {
            dir: 1,
            blocks: 1,
            share: Sharing::Link {
                ino,
                nlink: 2 + u32::from(ino < 100),
            },
        });
    }
    for ino in 0..100 {
        files.push(Made {
            dir: 2,
            blocks: 1,
            share: Sharing::Link { ino, nlink: 3 },
        });
    }
    for id in 0..1_000 {
        files.push(Made {
            dir: 1,
            blocks: 1,
            share: Sharing::Clone(id / 2),
        });
    }
    let index = made_scan(&env, &[0, 0], &files);
    let d1 = index.lookup([b"d1".as_slice()]).unwrap();
    let ids = [Some(d1)];
    let fresh = || vec![row("trash", Some(0), Some("exact"))];
    let asked = std::cell::Cell::new(0usize);
    let mut planned = fresh();
    super::plan_frees(&index, &ids, &mut planned, &|| {
        asked.set(asked.get() + 1);
        false
    })
    .unwrap();
    assert_eq!(planned[0].frees_kind, Some("lower_bound"));
    // Asked at each of the item's 3,000 rows of members, at each of the
    // 2,000 rows of links and 1,000 of clone members its groups' sizes are
    // read from, and twice at each of its 2,500 groups. Wherever the stop
    // comes, the plan fails at that very question, reading nothing more.
    let all = asked.get();
    assert!(all > 3_000 + 2_000 + 1_000 + 2 * 2_500, "asked {all} times");
    for at in (1..=all).step_by(all / 97 + 1).chain([all]) {
        asked.set(0);
        let made = super::plan_frees(&index, &ids, &mut fresh(), &|| {
            asked.set(asked.get() + 1);
            asked.get() >= at
        });
        assert!(
            matches!(made, Err(CoreError::PlanStopped)),
            "stopped at {at}: {made:?}"
        );
        assert_eq!(asked.get(), at, "asked again once stopped at {at}");
    }
}

#[test]
fn p5_core_15_a_plan_given_up_on_once_every_item_is_measured_stops_in_its_pass() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let env = TestEnv::new();
    let (modules, index, _) = linked_from_a_store(&env, 100);
    let caches = Caches::vendored();
    let q = query(&caches);
    // Given up on after the plan's last check between items, as it starts
    // on the groups: only the pass's own checks of the caller's flag can
    // stop it there.
    let stop = Arc::new(AtomicBool::new(false));
    let giving_up = Arc::clone(&stop);
    BEFORE_FREES.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || giving_up.store(true, Ordering::Relaxed)));
    });
    let made = super::clean_plan_until(&[item(modules)], &index, &q, Method::Trash, &stop);
    assert!(
        stop.load(Ordering::Relaxed),
        "the plan never reached its pass"
    );
    assert!(matches!(made, Err(CoreError::PlanStopped)), "{made:?}");
}

#[test]
fn p5_mcp_03_trash_unavailable_under_a_tool_call_names_no_flag() {
    // An MCP tool takes no --permanent: under a call, the hint leaves the
    // entry to the person; from a shell it is the command line's, as ever.
    let item = "/Volumes/CARD/DCIM";
    let errors: [fn() -> TrashError; 2] = [
        || TrashError::Unavailable("no Trash here".to_owned()),
        || TrashError::ByPathOnly("not moved".to_owned()),
    ];
    for error in errors {
        let shell = trash_error(item, error());
        let tool = crate::live::checked(|| trash_error(item, error()));
        assert_eq!(
            (tool.code, &tool.message, tool.retryable, tool.fixable_by),
            (
                shell.code,
                &shell.message,
                shell.retryable,
                shell.fixable_by
            )
        );
        assert!(
            shell.hint.as_deref().unwrap().contains("--permanent"),
            "{shell:?}"
        );
        let hint = tool.hint.unwrap();
        assert!(!hint.contains("--"), "{hint}");
        assert!(!hint.contains("duscope clean"), "{hint}");
        assert!(hint.contains("no Trash this tool can use"), "{hint}");
        assert!(hint.contains("the person"), "{hint}");
    }
}

/// A directory priced from the scan is priced at its stored totals, held
/// to the rows the walk was just compared with: a saved scan whose rows
/// match the tree but whose stored `cum_allocated` was lowered priced
/// `proj` at that figure, `exact`, and is now `index_corrupt`. Its rows are
/// held to the layout before they are read as one range: `proj`'s
/// `last_id` stretched over its sibling is refused too.
#[test]
fn p5_core_18_a_plan_holds_a_directorys_stored_totals_to_its_rows() {
    for (case, sql, failure) in [
        (
            "lowered",
            "UPDATE dirs SET cum_allocated = cum_allocated - 4096 \
             WHERE name = CAST('proj' AS BLOB)",
            "dirs row 1: its cum_allocated ",
        ),
        (
            "stretched",
            "UPDATE dirs SET last_id = (SELECT max(id) FROM files) \
             WHERE name = CAST('proj' AS BLOB)",
            "dirs row 4: its parent_id 0 and last_id 5 put it outside the subtree of the entry 1",
        ),
    ] {
        let env = TestEnv::new();
        let top = fs::canonicalize(env.tmp_dir()).unwrap().join("deep");
        fs::create_dir_all(top.join("proj/sub")).unwrap();
        fs::create_dir_all(top.join("zz")).unwrap();
        fs::write(top.join("proj/sub/deep.bin"), vec![3u8; 9000]).unwrap();
        fs::write(top.join("zz/other.bin"), vec![4u8; 9000]).unwrap();
        let index = scan_of(&env, &top);
        let caches = Caches::vendored();
        let q = query(&caches);
        let proj = top.join("proj");
        let plan = clean_plan(&[item(proj.clone())], &index, &q, Method::Trash).unwrap();
        assert_eq!(plan.changed_count(), 0, "{case}");
        assert_eq!(plan.plan.items[0].frees_kind, Some("exact"), "{case}");
        let index = edited(index, sql);
        match clean_plan(&[item(proj.clone())], &index, &q, Method::Trash) {
            Err(CoreError::IndexCorrupt { message, .. }) => {
                assert!(message.starts_with(failure), "{case}: {message}");
            }
            other => panic!("{case}: {other:?}"),
        }
    }
}

/// A saved scan this release writes counts nothing of a directory the
/// excludes kept it out of, and the plan adds its blocks back: a plan
/// prices the folder that holds two of them at what the scan read. A saved
/// scan v0.4.0 or an earlier release wrote, which counts such a directory
/// at its own size in every total above it, is of another major (2.1), and
/// opens for no plan.
#[test]
fn p5_core_18_a_plan_prices_excluded_directories_and_no_earlier_releases_scan_opens() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("proj");
    fs::create_dir_all(top.join("app/cache")).unwrap();
    fs::create_dir_all(top.join("app/out")).unwrap();
    fs::write(top.join("app/main.rs"), vec![1u8; 3000]).unwrap();
    fs::write(top.join("app/cache/blob.bin"), vec![2u8; 9000]).unwrap();
    fs::write(top.join("app/out/obj.o"), vec![3u8; 5000]).unwrap();
    let opts = WalkOptions {
        excludes: duscope_walk::glob::Set::new(
            [
                &globset::Glob::new("app/cache").unwrap(),
                &globset::Glob::new("app/out").unwrap(),
            ],
            duscope_walk::glob::Limits::Shell,
        )
        .unwrap(),
        ..WalkOptions::default()
    };
    // The scan saved under `name`, rolled up as this release does or, with
    // `as_before`, as earlier releases did and marked 2.1, as they marked it.
    let saved = |name: &str, as_before: bool| {
        let mut arena = Arena::new(Attrs::Basic);
        walk(&top, &opts, |e| arena.push(e).unwrap()).unwrap();
        if as_before {
            let excluded: Vec<DirId> = arena.skipped().keys().copied().collect();
            for dir in excluded {
                arena.dir_mut(dir).flags &= !DirRec::EXCLUDED;
            }
        }
        let rollup = roll_up(&mut arena);
        let meta = meta(&top);
        let dir = env.tmp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
        let file = index_path(&dir, &meta.scan_id);
        if as_before {
            crate::index::writer::totals::marked(&file, "2.1");
        }
        Index::open(&file)
    };
    let caches = Caches::vendored();
    let q = query(&caches);
    let app = top.join("app");
    let figures = |index: &Index| {
        let plan = clean_plan(&[signed(&app)], index, &q, Method::Trash).unwrap();
        let item = &plan.plan.items[0];
        (
            plan.changed_count(),
            item.allocated_bytes,
            item.frees_bytes,
            item.frees_kind,
            plan.plan.total_frees_bytes,
        )
    };
    let now = saved("now", false).unwrap();
    match saved("before", true) {
        Err(CoreError::IndexVersion { found, .. }) => assert_eq!(found, "2.1"),
        other => panic!("{other:?}"),
    }
    let excluded = "SELECT cum_apparent FROM dirs WHERE flags & 3072 != 0 ORDER BY id";
    let stored = |index: &Index| -> Vec<i64> {
        let mut stmt = index.db().prepare(excluded).unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(stored(&now), [0, 0]);
    // What the scan read, the two excluded folders' own blocks included,
    // and what lies in them, which a walk finds.
    let all = ["", "main.rs", "cache", "out", "cache/blob.bin", "out/obj.o"]
        .iter()
        .map(|p| blocks(&app.join(p)))
        .sum::<u64>();
    let want = (0, all, Some(all), Some("upper_bound"), all);
    assert_eq!(figures(&now), want);
}

/// `t3` holding `p` (1), which holds `f.txt` (2) and the empty `e` (3), or
/// with `two_files` `f.txt` (2), `g.txt` (3) and `e` (4), saved.
fn small_tree(env: &TestEnv, two_files: bool) -> (PathBuf, Index) {
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("t3");
    fs::create_dir_all(top.join("p/e")).unwrap();
    fs::write(top.join("p/f.txt"), vec![7u8; 5000]).unwrap();
    if two_files {
        fs::write(top.join("p/g.txt"), vec![8u8; 7000]).unwrap();
    }
    let index = scan_of(env, &top);
    (top, index)
}

/// `index` changed by the statements of `sql`.
fn forged(index: Index, sql: &str) -> Index {
    let file = index.file().to_owned();
    drop(index);
    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch(sql)
        .unwrap();
    Index::open(&file).unwrap()
}

/// A row of 100 GB, `ghost.bin` (4), put under `e` (3) of [`small_tree`],
/// which gets `e_change` (a flag the scan sets on a directory it did not
/// enter, or an error); `e`, `p` and the root take it in and count it, and
/// `type_stats` and `scan_meta` too, so that every figure agrees.
fn ghost_under_e(e_change: &str) -> String {
    format!(
        "UPDATE dirs SET {e_change}, files_end = 4, last_id = 4 WHERE id = 3;
         UPDATE dirs SET last_id = 4 WHERE id IN (0, 1);
         UPDATE dirs SET cum_apparent = cum_apparent + 100000000000,
             cum_allocated = cum_allocated + 100000000000,
             cum_du_compatible = cum_du_compatible + 100000000000,
             n_files = n_files + 1 WHERE id IN (0, 1, 3);
         INSERT INTO files VALUES (4, 3, CAST('ghost.bin' AS BLOB), 100000000000, 100000000000,
             1, 1700000000000000000, 1700000000000000000, NULL, NULL, NULL, NULL, NULL, 1,
             'file', 0, 'bin');
         INSERT INTO type_stats VALUES ('bin', 1, 100000000000, 100000000000);
         UPDATE scan_meta SET value = 5 WHERE key = 'n_entries';"
    )
}

/// A directory the scan listed without entering (an exclude kept it out,
/// or it is an automount point the kernel had not mounted) holds no rows:
/// one whose `files_end` and `last_id` take in a row of 100 GB under it is
/// refused by `scans --check` and by a plan of the directory above it,
/// where the plan priced that directory at 100 GB `exact` from a tree of a
/// few KiB.
#[test]
fn p5_core_18_a_directory_the_scan_did_not_enter_holds_no_rows() {
    for (case, flag) in [
        ("excluded", 1 << 10),
        ("excluded cache", 1 << 11),
        ("automount", AUTOMOUNT),
    ] {
        let env = TestEnv::new();
        let (top, index) = small_tree(&env, false);
        let index = forged(index, &ghost_under_e(&format!("flags = flags | {flag}")));
        let refused = "dirs row 3: the scan listed it without entering it, yet its files_end 4 \
                       and last_id 4 put rows under it";
        let layout = crate::check::rows_keep_the_layout(&index).map_err(|e| e.to_string());
        assert_eq!(layout, Err(refused.to_owned()), "{case}");
        let caches = Caches::vendored();
        let q = query(&caches);
        match clean_plan(&[item(top.join("p"))], &index, &q, Method::Trash) {
            Err(CoreError::IndexCorrupt { message, .. }) => {
                assert!(message.ends_with(refused), "{case}: {message}");
            }
            other => panic!("{case}: {other:?}"),
        }
    }
}

/// Rows under a directory the scan did not read whole (a wide
/// directory's read can fail part way, after the entries read before it
/// were saved) are left out of what a plan's walk compares with the rows,
/// so the plan cannot price the directory above them from its stored
/// totals: it prices it from the walk, as one the scan did not read,
/// `upper_bound`, where it priced it at the 100 GB of a row no walk
/// compared.
#[test]
fn p5_core_18_rows_no_walk_compares_price_a_directory_from_the_walk() {
    let env = TestEnv::new();
    let (top, index) = small_tree(&env, false);
    let index = forged(index, &ghost_under_e("errors = 13"));
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = clean_plan(&[item(top.join("p"))], &index, &q, Method::Trash).unwrap();
    let walked: u64 = ["p", "p/f.txt", "p/e"]
        .iter()
        .map(|p| blocks(&top.join(p)))
        .sum();
    let item = &plan.plan.items[0];
    assert_eq!(
        (item.allocated_bytes, item.frees_bytes, item.frees_kind),
        (walked, Some(walked), Some("upper_bound"))
    );
    assert!(plan.unmeasured(0));
    assert_eq!(plan.changed_count(), 0);
}

/// A file marked a later link, or charged none of its bytes, that no
/// hard-link or clone group places after another member is refused: the
/// directories above it, their totals lowered by its bytes, priced the
/// directory that holds it short of what deleting it frees, `exact`. So
/// is one that is its own group's first member.
#[test]
fn p5_core_18_a_plan_refuses_a_file_uncharged_outside_its_groups() {
    let later = "UPDATE files SET flags = flags | 4096, charged = 0 WHERE id = 2;
         UPDATE dirs SET cum_apparent = cum_apparent - f.apparent,
             cum_allocated = cum_allocated - f.allocated,
             cum_du_compatible = cum_du_compatible - f.allocated
             FROM (SELECT apparent, allocated FROM files WHERE id = 2) AS f
             WHERE dirs.id IN (0, 1);";
    let uncharged = "UPDATE files SET charged = 0 WHERE id = 2;
         UPDATE dirs SET cum_allocated = cum_allocated - f.allocated
             FROM (SELECT allocated FROM files WHERE id = 2) AS f
             WHERE dirs.id IN (0, 1);";
    let not_a_link = "files row 2: it is a later link (flag bit 12) of no hard-link group \
                      whose first link comes before it";
    let not_a_clone = "files row 2: it is charged none of its bytes, and is neither a later \
                       link nor a clone of a group whose first member comes before it";
    for (case, sql, refused) in [
        ("later link", later.to_owned(), not_a_link),
        (
            "later link, its own group's first",
            format!(
                "{later} INSERT INTO shared_members VALUES (2, 2, NULL);
                 INSERT INTO hardlinks VALUES (1, 2, 2, 2, 1);"
            ),
            not_a_link,
        ),
        ("uncharged", uncharged.to_owned(), not_a_clone),
        (
            "uncharged, its own clone group's first",
            format!(
                "{uncharged} INSERT INTO shared_members VALUES (2, NULL, 2);
                 INSERT INTO clones VALUES (1, 2, 2);"
            ),
            not_a_clone,
        ),
    ] {
        let env = TestEnv::new();
        let (top, index) = small_tree(&env, true);
        let index = forged(index, &sql);
        let caches = Caches::vendored();
        let q = query(&caches);
        match clean_plan(&[item(top.join("p"))], &index, &q, Method::Trash) {
            Err(CoreError::IndexCorrupt { message, .. }) => {
                assert!(message.ends_with(refused), "{case}: {message}");
            }
            other => panic!("{case}: {other:?}"),
        }
    }
}

/// A row with a negative size is refused: `f.txt` holding `g.txt`'s bytes
/// and a million more and `g.txt` minus a million add up, as signed values,
/// to what the walk finds, and the totals stored as 2^64 - 1 are what the
/// unsigned sum makes, so the plan priced the directory at 2^64 - 1 bytes,
/// `exact`.
#[test]
fn p5_core_18_a_plan_refuses_a_negative_size() {
    let env = TestEnv::new();
    let (top, index) = small_tree(&env, true);
    let index = forged(
        index,
        "UPDATE files SET allocated = allocated + 1000000 + (SELECT allocated FROM files
             WHERE id = 3) WHERE id = 2;
         UPDATE files SET allocated = -1000000 WHERE id = 3;
         UPDATE dirs SET cum_allocated = -1, cum_du_compatible = -1 WHERE id IN (0, 1);",
    );
    let caches = Caches::vendored();
    let q = query(&caches);
    match clean_plan(&[item(top.join("p"))], &index, &q, Method::Trash) {
        Err(CoreError::IndexCorrupt { message, .. }) => {
            assert!(
                message.ends_with("files row 3: its allocated -1000000 is negative"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
}

/// An export's walk of a directory holds the directory's rows to the
/// layout before it hands one to the writer, for a caller other than the
/// `export` verb (which holds them before its own checks): `e` (3) naming
/// the root as its parent, though it lies in `p`'s ids, fails
/// `index_corrupt` with no row of `p`'s written, where the walk wrote `p`
/// and `f.txt` before it met `e`.
#[test]
fn p5_core_18_an_export_of_a_directory_writes_no_row_of_a_broken_layout() {
    use crate::interchange::flat::{self, Flat};
    let env = TestEnv::new();
    let (_, index) = small_tree(&env, false);
    let index = forged(index, "UPDATE dirs SET parent_id = 0 WHERE id = 3;");
    let mut out = Vec::new();
    let err = flat::write(&index, 1, Flat::Ndjson, &mut out).unwrap_err();
    match err {
        CoreError::IndexCorrupt { message, .. } => {
            assert!(message.starts_with("dirs row 3: "), "{message}")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(String::from_utf8_lossy(&out), "");
}

/// A directory entry of a made-up scan's stream, every figure 0.
fn dir_entry(name: &[u8], parent: u32, dir: u32) -> duscope_walk::ScanEvent {
    duscope_walk::ScanEvent::Entry(Entry {
        name: duscope_walk::NameRef::from(name),
        parent: duscope_walk::DirId::new(parent),
        dir: Some(duscope_walk::DirId::new(dir)),
        kind: duscope_walk::Kind::Dir,
        apparent: 0,
        allocated: 0,
        mtime_ns: 0,
        ctime_ns: 0,
        nlink: 1,
        dev: 7,
        ino: 0,
        mnt_id: 7,
        share: duscope_walk::Share::None,
        boundary: Boundary::None,
        flags: duscope_walk::Flags::empty(),
        full: None,
    })
}

/// A saved scan, written under `scans`, of the directory `root` holding
/// `item`, in which the scan found a chain of `levels` directories of
/// `name`-byte names, each holding `beside` directories it could not read,
/// and the deepest `bottom` more. Its file.
fn unread_below(
    root: &Path,
    scans: &Path,
    levels: u32,
    name: usize,
    beside: u32,
    bottom: u32,
) -> PathBuf {
    let long = vec![b'd'; name];
    let root_name = root.file_name().unwrap().as_encoded_bytes();
    let mut events = vec![dir_entry(root_name, 0, 0), dir_entry(b"item", 0, 1)];
    let (mut at, mut next) = (1, 2);
    for level in 0..=levels {
        let count = if level == levels { bottom } else { beside };
        for i in 0..count {
            events.push(dir_entry(format!("u{i}").as_bytes(), at, next));
            events.push(duscope_walk::ScanEvent::DirClosed {
                dir: duscope_walk::DirId::new(next),
                errno: Some(13),
            });
            next += 1;
        }
        if level < levels {
            events.push(dir_entry(&long, at, next));
            at = next;
            next += 1;
        }
    }
    let mut arena = Arena::new(Attrs::Basic);
    for event in events {
        arena.push(event).unwrap();
    }
    let rollup = roll_up(&mut arena);
    let meta = meta(root);
    fs::create_dir_all(scans).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, scans).unwrap();
    index_path(scans, &meta.scan_id)
}

/// The plan's item in a scan [`unread_below`] made: `item` under its root.
fn unread_item(index: &Index) -> PathBuf {
    Path::new(OsStr::from_bytes(&index.meta().root)).join("item")
}

/// P5-SEC-19: a plan for a directory under which the scan did not
/// enter 20,000 directories, each under 10 of 200-byte names (paths of
/// 2 KB), holds their ids, not a path for each of them: measured from
/// outside, in a child process.
#[test]
fn p5_sec_19_a_plan_holds_no_path_for_each_directory_the_scan_did_not_enter() {
    if !measurable() {
        return;
    }
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("item")).unwrap();
    let scans = env.tmp_dir().join("scans");
    // A plan of a small one first, so that what a process's first plan
    // brings in (the code it runs, the allocator's first pools) is not
    // counted against the large one.
    unread_below(&root, &scans.join("warm"), 2, 200, 0, 20);
    unread_below(&root, &scans.join("deep"), 10, 200, 0, 20_000);
    in_a_child(
        &env,
        "clean::tests::p5_sec_19_a_plan_in_a_child_process",
        &scans,
    );
}

#[test]
#[ignore = "run in a child process by p5_sec_19_a_plan_holds_no_path_for_each_directory_the_scan_did_not_enter"]
fn p5_sec_19_a_plan_in_a_child_process() {
    let Some(scans) = measuring("clean::tests::p5_sec_19_a_plan_in_a_child_process") else {
        return;
    };
    let opened = |which: &str| {
        let id = meta(Path::new("/")).scan_id;
        Index::open(&index_path(&scans.join(which), &id)).unwrap()
    };
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan =
        |index: &Index| clean_plan(&[item(unread_item(index))], index, &q, Method::Trash).unwrap();
    plan(&opened("warm"));
    let index = opened("deep");
    let (plan, grew) = grown(|| plan(&index));
    // The folder on disk is empty: what the scan found under it has gone.
    assert_eq!(plan.plan.items[0].kind, "dir");
    assert_eq!(plan.changed_count(), 1);
    eprintln!("the plan raised the peak by {grew} bytes");
    assert!(grew < 12 << 20, "the plan raised the peak by {grew} bytes");
}

/// P5-SEC-19: a plan for a directory under which the scan did not enter a
/// directory at each level of a chain takes a time that grows with the
/// depth, not with its square: eight times as deep, 1,600 levels of
/// 200-byte names against 200, takes less than 16 times as long, where a
/// plan that spells the path of each such directory takes 64 times as
/// long, and one that hashes every prefix of each of them 512. The least
/// of up to ten plans each, taken in turns, so that a load that comes and
/// goes slows both alike.
#[test]
fn p5_sec_19_a_plans_time_grows_less_than_the_square_of_the_depth() {
    use std::time::Instant;
    const SHALLOW: u32 = 200;
    const DEEP: u32 = 1_600;
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("item")).unwrap();
    let opened = |levels: u32, dir: &str| {
        Index::open(&unread_below(
            &root,
            &env.tmp_dir().join(dir),
            levels,
            200,
            1,
            1,
        ))
        .unwrap()
    };
    let (shallow_index, deep_index) = (opened(SHALLOW, "a"), opened(DEEP, "b"));
    let caches = Caches::vendored();
    let q = query(&caches);
    let timed = |index: &Index| {
        let start = Instant::now();
        let plan = clean_plan(&[item(root.join("item"))], index, &q, Method::Trash).unwrap();
        assert_eq!(plan.changed_count(), 1);
        start.elapsed()
    };
    timed(&shallow_index);
    let (mut shallow, mut deep) = (Duration::MAX, Duration::MAX);
    for _ in 0..10 {
        shallow = shallow.min(timed(&shallow_index));
        deep = deep.min(timed(&deep_index));
        // Within the bound, or so far past it that no load explains it.
        if deep < shallow * 16 || deep > shallow * 64 {
            break;
        }
    }
    eprintln!("{shallow:?} at {SHALLOW} levels, {deep:?} at {DEEP}");
    assert!(
        deep < shallow * 16,
        "{shallow:?} at {SHALLOW} levels, {deep:?} at {DEEP}"
    );
}

/// A plan finds each directory the scan did not enter by its name, at each
/// level, among siblings whose names sort around it once a `/` follows
/// them: what is under them now, and what changed there, changes no
/// figure, and a change beside them does.
#[test]
fn p5_sec_19_a_plan_finds_each_directory_the_scan_did_not_enter_by_name() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("proj");
    for dir in ["a/c/in", "a.b/c/in", "a-b/c", "a/c2/deeper/c/in", "a/d"] {
        fs::create_dir_all(top.join(dir)).unwrap();
    }
    for file in [
        "a/c/in/x",
        "a.b/c/in/x",
        "a-b/c/x",
        "a/c2/deeper/c/in/x",
        "a/d/x",
    ] {
        fs::write(top.join(file), vec![3u8; 5000]).unwrap();
    }
    let mut arena = Arena::new(Attrs::Basic);
    let opts = WalkOptions {
        excludes: duscope_walk::glob::Set::new(
            [
                &globset::Glob::new("a/c").unwrap(),
                &globset::Glob::new("a.b/c").unwrap(),
                &globset::Glob::new("a/c2/deeper/c").unwrap(),
            ],
            duscope_walk::glob::Limits::Shell,
        )
        .unwrap(),
        ..WalkOptions::default()
    };
    walk(&top, &opts, |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let meta = meta(&top);
    let dir = env.tmp_dir().join("index");
    fs::create_dir_all(&dir).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &meta.scan_id)).unwrap();
    let caches = Caches::vendored();
    let q = query(&caches);
    let under = [
        top.join("a/c/in/x"),
        top.join("a.b/c/in/x"),
        top.join("a/c2/deeper/c/in/x"),
    ];
    for item_dir in [top.join("a"), top.join("a.b"), top.join("a/c2")] {
        let plan = clean_plan(&[signed(&item_dir)], &index, &q, Method::Trash).unwrap();
        assert_eq!(plan.changed_count(), 0, "{}", item_dir.display());
        assert!(plan.unmeasured(0), "{}", item_dir.display());
    }
    for file in &under {
        fs::write(file, vec![3u8; 9000]).unwrap();
    }
    for item_dir in [top.join("a"), top.join("a.b"), top.join("a/c2")] {
        let plan = clean_plan(&[signed(&item_dir)], &index, &q, Method::Trash).unwrap();
        assert_eq!(plan.changed_count(), 0, "{}", item_dir.display());
    }
    // `a-b/c`, entered, beside `a/c` and `a.b/c`, which were not.
    fs::write(top.join("a-b/c/x"), vec![3u8; 9000]).unwrap();
    let plan = clean_plan(&[item(top.join("a-b"))], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
    fs::write(top.join("a/d/x"), vec![3u8; 9000]).unwrap();
    let plan = clean_plan(&[item(top.join("a"))], &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.changed_count(), 1);
}

/// A chain of `levels` directories of `name`-byte names `d…d` below `top`,
/// the deepest holding `wide` empty directories `u0`… and the files
/// `files`, each holding its name. It is made a few levels at a time and
/// renamed into place, so that no path past macOS's `PATH_MAX` (1,024
/// bytes) is handed to the kernel, and `top` and all it holds are removed
/// so when this is dropped.
struct Chain {
    top: PathBuf,
    name: String,
    /// The levels of a part: what a path handed to the kernel holds.
    part: usize,
}

impl Chain {
    fn new(top: &Path, levels: usize, name: usize, wide: usize, files: &[&str]) -> Chain {
        let long = "d".repeat(name);
        let parts = top.with_extension("parts");
        // A part's deepest path, one more name and a short one below it,
        // within 1,000 bytes.
        let room = 1_000usize.saturating_sub(parts.as_os_str().len() + 32);
        let part = (room / (name + 1)).saturating_sub(1).max(1);
        fs::create_dir_all(top).unwrap();
        fs::create_dir_all(&parts).unwrap();
        let sizes: Vec<usize> = (0..levels)
            .step_by(part)
            .map(|at| part.min(levels - at))
            .collect();
        let deepest = |n: usize| {
            let mut dir = parts.join(n.to_string());
            for _ in 0..sizes[n] {
                dir.push(&long);
            }
            dir
        };
        for n in 0..sizes.len() {
            fs::create_dir_all(deepest(n)).unwrap();
        }
        let bottom = sizes.len().checked_sub(1).map_or(top.to_owned(), deepest);
        for u in 0..wide {
            fs::create_dir(bottom.join(format!("u{u}"))).unwrap();
        }
        for file in files {
            fs::write(bottom.join(file), file).unwrap();
        }
        // Joined from the bottom: each part's chain moves below the deepest
        // directory of the part above it, and the first below `top`.
        for n in (1..sizes.len()).rev() {
            let from = parts.join(n.to_string()).join(&long);
            fs::rename(from, deepest(n - 1).join(&long)).unwrap();
        }
        if !sizes.is_empty() {
            fs::rename(parts.join("0").join(&long), top.join(&long)).unwrap();
        }
        fs::remove_dir_all(&parts).unwrap();
        Chain {
            top: top.to_owned(),
            name: long,
            part,
        }
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        // From the top, the chain below a part's levels moves out beside
        // it, what is left is removed, and so on with what moved.
        let mut at = self.top.clone();
        for cut in 0.. {
            let mut below = at.clone();
            for _ in 0..self.part {
                below.push(&self.name);
            }
            let out = self.top.with_extension(format!("cut{cut}"));
            let moved = fs::rename(&below, &out).is_ok();
            let _ = fs::remove_dir_all(&at);
            if !moved {
                break;
            }
            at = out;
        }
    }
}

/// Unix nanoseconds now.
fn now_ns() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap()
}

/// The saved scan of `root`, written in `dir`, recorded as taken with
/// `options` (`scan_meta.options`) and started now. Its walk leaves out
/// `**/*.log`, as the scan's own compiles `--exclude '*.log'`, the
/// configuration's `[excludes]` or an ignore file's `*.log`: the files
/// the options of these tests leave out.
fn logs_left_out(root: &Path, dir: &Path, options: &str) -> Index {
    let glob = globset::GlobBuilder::new("**/*.log")
        .literal_separator(true)
        .build()
        .unwrap();
    let opts = WalkOptions {
        excludes: duscope_walk::glob::Set::new(&[glob], duscope_walk::glob::Limits::of(false))
            .unwrap(),
        ..WalkOptions::default()
    };
    let mut arena = Arena::new(Attrs::Basic);
    walk(root, &opts, |e| arena.push(e).unwrap()).unwrap();
    let rollup = roll_up(&mut arena);
    let meta = ScanMeta {
        options: options.to_owned(),
        started_at: now_ns(),
        ..meta(root)
    };
    fs::create_dir_all(dir).unwrap();
    IndexWriter::write(&arena, &rollup, &meta, dir).unwrap();
    Index::open(&index_path(dir, &meta.scan_id)).unwrap()
}

/// The options of a scan that left out `*.log`: by a pattern, and by an
/// ignore file, `ignore`, which this writes.
fn log_rules(ignore: &Path) -> [String; 2] {
    fs::write(ignore, b"*.log\n").unwrap();
    [
        r#"{"excludes":["*.log"]}"#.to_owned(),
        format!(r#"{{"ignore_files":[{:?}]}}"#, ignore.to_str().unwrap()),
    ]
}

/// Under a tool call ([`crate::live::checked`]) a plan reads the scan's
/// rules within their budget: its patterns while there are at most 1,024
/// of them holding at most 64 KiB, its `--ignore-from` files while they
/// hold at most 1 MiB together. Within it, a log the scan left out is left
/// out again, and the folder holding it is priced from the scan and a walk;
/// past it, the rules are dropped, and the log makes the folder read as
/// changed since the scan. From a shell the same rules are read whatever
/// their size.
#[test]
fn p5_test_08b_a_tool_calls_plan_reads_the_scans_rules_within_their_budget() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let top = base.join("top");
    fs::create_dir_all(top.join("d")).unwrap();
    fs::write(top.join("d/a.bin"), vec![1u8; 3000]).unwrap();
    fs::write(top.join("d/x.log"), b"log").unwrap();
    // `*.log`, then patterns of folders, which leave out no file: counted
    // in the budget, compiled into nothing, so that only the budget tells.
    let patterns = |folders: usize, text: usize| -> String {
        let mut all = vec!["*.log".to_owned()];
        all.extend((0..folders).map(|i| format!("never-{i}/")));
        if text > 0 {
            all.push(format!("{}/", "n".repeat(text - 6)));
        }
        let held: usize = all.iter().map(String::len).sum();
        assert!(text == 0 || held == text, "{held}");
        serde_json::json!({ "excludes": all }).to_string()
    };
    // Ignore files of these sizes, each leaving out `*.log`, the rest
    // comments.
    let ignoring = |sizes: &[usize]| -> String {
        let files: Vec<String> = sizes
            .iter()
            .enumerate()
            .map(|(i, &bytes)| {
                let mut text = b"*.log\n".to_vec();
                while text.len() < bytes {
                    text.extend_from_slice(b"# a comment, which holds no pattern\n");
                }
                text.truncate(bytes);
                let path = base.join(format!("ignore-{bytes}-{i}"));
                fs::write(&path, text).unwrap();
                path.to_str().unwrap().to_owned()
            })
            .collect();
        serde_json::json!({ "ignore_files": files }).to_string()
    };
    let cases = [
        ("a pattern", patterns(0, 0), true),
        ("1,024 patterns", patterns(1023, 0), true),
        ("1,025 patterns", patterns(1024, 0), false),
        ("64 KiB of patterns", patterns(0, 64 << 10), true),
        (
            "a byte past 64 KiB of patterns",
            patterns(0, (64 << 10) + 1),
            false,
        ),
        ("an ignore file", ignoring(&[6]), true),
        ("1 MiB of ignore files", ignoring(&[1 << 19, 1 << 19]), true),
        (
            "a byte past 1 MiB of ignore files",
            ignoring(&[1 << 19, (1 << 19) + 1]),
            false,
        ),
    ];
    let caches = Caches::vendored();
    let q = query(&caches);
    for (n, (case, options, within)) in cases.iter().enumerate() {
        let index = logs_left_out(&top, &base.join(format!("scan-{n}")), options);
        let plan = || clean_plan(&[item(top.join("d"))], &index, &q, Method::Trash).unwrap();
        assert_eq!(
            plan().priced,
            [super::Priced::Partly],
            "{case}: from a shell"
        );
        let call = crate::live::checked(plan);
        let want = if *within {
            super::Priced::Partly
        } else {
            super::Priced::Changed
        };
        assert_eq!(call.priced, [want], "{case}: in a tool call");
        assert_eq!(call.changed_count(), usize::from(!*within), "{case}");
    }
}

/// Whether the test may mount: run as root, with `DUSCOPE_TEST_PLATFORM=1`.
#[cfg(target_os = "linux")]
fn may_mount() -> bool {
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1")
        || duscope_walk::effective_uid() != 0
    {
        eprintln!("skipped: run as root with DUSCOPE_TEST_PLATFORM=1");
        return false;
    }
    true
}

/// A filesystem mounted by `mount args… at`, unmounted with whatever is
/// mounted under it, wherever that has gone, when dropped.
#[cfg(target_os = "linux")]
struct Mounted<'a>(&'a TestEnv, PathBuf);

#[cfg(target_os = "linux")]
impl<'a> Mounted<'a> {
    fn new(env: &'a TestEnv, args: &[&OsStr], at: &Path) -> Mounted<'a> {
        let out = env.command("mount").args(args).arg(at).output().unwrap();
        assert!(
            out.status.success(),
            "mount {args:?} {}: {}",
            at.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        Mounted(env, at.to_owned())
    }
}

#[cfg(target_os = "linux")]
impl Drop for Mounted<'_> {
    fn drop(&mut self) {
        let _ = self.0.command("umount").arg("-R").arg(&self.1).output();
    }
}

/// The act reads the mount table again before it moves a folder to the
/// Trash: a directory bound in a planned folder after its plan keeps the
/// folder where it is, and the item fails `refused_path`, the person's to
/// fix and not to retry; a folder put in the planned one's place since,
/// holding such a mount, fails `path_changed`, the plan's folder being
/// gone. The tree lies on a tmpfs of the test's own, which holds no home
/// Trash: a move that went ahead would go to the tmpfs's own Trash, never
/// to a home's.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "mounts a tmpfs and bind mounts; root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_test_08b_linux_a_mount_made_in_a_folder_after_its_plan_keeps_it_out_of_the_trash() {
    let env = TestEnv::new();
    if !may_mount() {
        return;
    }
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let (volume, outside) = (base.join("volume"), base.join("outside"));
    fs::create_dir_all(&volume).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("bound.bin"), vec![3u8; 2000]).unwrap();
    let tmpfs = [OsStr::new("-t"), OsStr::new("tmpfs"), OsStr::new("tmpfs")];
    let _volume = Mounted::new(&env, &tmpfs, &volume);
    let root = volume.join("root");
    for name in ["kept", "replaced"] {
        fs::create_dir_all(root.join(name).join("m")).unwrap();
        fs::write(root.join(name).join("a.bin"), vec![1u8; 3000]).unwrap();
    }
    let index = scan_of(&env, &root);
    let caches = Caches::vendored();
    let q = query(&caches);
    let items = [item(root.join("kept")), item(root.join("replaced"))];
    let mut plan = clean_plan(&items, &index, &q, Method::Trash).unwrap();
    assert!(
        plan.plan.items.iter().all(|i| i.action == "trash"),
        "{:?}",
        plan.plan.items
    );
    // Since the plan: a directory bound in `kept`, and `replaced` moved
    // away for a folder of its name holding the same.
    let bind = OsStr::new("--bind");
    let _kept = Mounted::new(&env, &[bind, outside.as_os_str()], &root.join("kept/m"));
    fs::rename(root.join("replaced"), root.join("away")).unwrap();
    fs::create_dir_all(root.join("replaced/m")).unwrap();
    let _replaced = Mounted::new(&env, &[bind, outside.as_os_str()], &root.join("replaced/m"));
    let outcome = clean_execute(&mut plan);
    assert_eq!((outcome.trashed_count, outcome.failed_count), (0, 2));
    let errors: Vec<_> = plan
        .plan
        .items
        .iter()
        .map(|i| i.error.as_ref().unwrap())
        .collect();
    let refused = errors[0];
    assert_eq!(
        (refused.code, refused.retryable, refused.fixable_by),
        ("refused_path", false, "user"),
        "{errors:?}"
    );
    assert_eq!(errors[1].code, "path_changed", "{errors:?}");
    // Nothing moved: everything where it was, and no Trash on the tmpfs.
    for file in [
        "kept/a.bin",
        "kept/m/bound.bin",
        "away/a.bin",
        "replaced/m/bound.bin",
    ] {
        assert!(root.join(file).is_file(), "{file}");
    }
    assert!(fs::symlink_metadata(volume.join(".Trash-0")).is_err());
}

/// A plan's walk of a folder lists a mount in it without entering it, and
/// says so: the walk of a folder with a tmpfs mounted in it, holding a 4 MiB
/// file, tells of a mount, and counts nothing of the tmpfs.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "mounts a tmpfs; root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_test_08b_linux_a_plans_walk_tells_of_a_mount_it_does_not_enter() {
    let env = TestEnv::new();
    if !may_mount() {
        return;
    }
    let dir = fs::canonicalize(env.tmp_dir()).unwrap().join("d");
    fs::create_dir_all(dir.join("m")).unwrap();
    fs::write(dir.join("a.bin"), vec![1u8; 3000]).unwrap();
    let tmpfs = [OsStr::new("-t"), OsStr::new("tmpfs"), OsStr::new("tmpfs")];
    let _tmpfs = Mounted::new(&env, &tmpfs, &dir.join("m"));
    fs::write(dir.join("m/big.bin"), vec![2u8; 4 << 20]).unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let walk = walked(&dir, &std::collections::HashSet::new(), &stop, None);
    assert!(walk.mount, "{walk:?}");
    assert!(!walk.failed, "{walk:?}");
    assert_eq!(walk.tally.files, 1, "{walk:?}");
    assert!(walk.allocated < 1 << 20, "{walk:?}");
}

/// The directories at the bottom of the chain of
/// [`p5_core_35_a_plan_under_the_scans_excludes_holds_no_path_for_each_directory_it_has_yet_to_read`],
/// and its levels.
const PENDING: (usize, usize) = (2_000, 100);

/// P5-CORE-35: under the scan's excludes (`--exclude '*.log'`, and an
/// ignore file's `*.log`), a plan for a directory that holds 2,000 empty
/// directories at the bottom of a chain of 100 levels of 200-byte names
/// (paths of 20 KB), which its walk lists before it reads them, holds a
/// name and a parent for each, not its path: measured from outside, in a
/// child process, to the bound of
/// [`p5_sec_19_a_plan_holds_no_path_for_each_directory_the_scan_did_not_enter`].
/// A log at each end of the chain, left out by the scan, is left out by the
/// plan, matched by its path below the scan's root.
#[test]
fn p5_core_35_a_plan_under_the_scans_excludes_holds_no_path_for_each_directory_it_has_yet_to_read()
{
    if !measurable() {
        return;
    }
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let (wide, levels) = PENDING;
    // A small one first, planned first in the child, so that what a
    // process's first plan brings in is not counted against the large one.
    let _chains = [("warm", 2, 20), ("deep", levels, wide)].map(|(tree, levels, wide)| {
        let top = base.join(tree).join("item");
        let chain = Chain::new(&top, levels, 200, wide, &["a.log"]);
        fs::write(top.join("a.log"), b"log").unwrap();
        chain
    });
    for (n, options) in log_rules(&base.join("ignore")).iter().enumerate() {
        let scans = base.join(format!("scans{n}"));
        for tree in ["warm", "deep"] {
            logs_left_out(&base.join(tree), &scans.join(tree), options);
        }
        in_a_child(
            &env,
            "clean::tests::p5_core_35_a_plan_in_a_child_process",
            &scans,
        );
    }
}

#[test]
#[ignore = "run in a child process by p5_core_35_a_plan_under_the_scans_excludes_holds_no_path_for_each_directory_it_has_yet_to_read"]
fn p5_core_35_a_plan_in_a_child_process() {
    let Some(scans) = measuring("clean::tests::p5_core_35_a_plan_in_a_child_process") else {
        return;
    };
    let opened = |tree: &str| {
        let id = meta(Path::new("/")).scan_id;
        Index::open(&index_path(&scans.join(tree), &id)).unwrap()
    };
    let caches = Caches::vendored();
    let q = query(&caches);
    let plan = |index: &Index| {
        let path = Path::new(OsStr::from_bytes(&index.meta().root)).join("item");
        clean_plan(&[item(path)], index, &q, Method::Trash).unwrap()
    };
    let warm = plan(&opened("warm"));
    assert_eq!(warm.priced, [super::Priced::Partly]);
    let index = opened("deep");
    let (plan, grew) = grown(|| plan(&index));
    // What the scan saw, and the logs it left out, left out again.
    assert_eq!(plan.priced, [super::Priced::Partly]);
    eprintln!(
        "{}: the plan raised the peak by {grew} bytes",
        index.meta().options
    );
    assert!(grew < 12 << 20, "the plan raised the peak by {grew} bytes");
}

/// P5-CORE-35: under the scan's excludes (`--exclude '*.log'`, and an
/// ignore file's `*.log`), what a plan's walk does for each entry of a
/// chain, the matching of its files included, takes a time that grows with
/// the depth, not with its square: eight times as deep, 1,600 levels of
/// 200-byte names against 200, each level holding nine files and a log,
/// takes less than 16 times as long, where building each entry's path from
/// its parent's whole path takes 64 times as long. The entries are given
/// as the walk delivers them, without the walk, whose own time on macOS
/// grows with the square of a chain's depth (in the kernel). The least of
/// up to thirty runs each, taken in turns, so that a load that comes and
/// goes slows both alike, and no one slow run fails it. It gives up after
/// ten of each where all are past twice the bound, as they are for matching
/// that grows with the square.
#[test]
fn p5_core_35_a_plans_matching_under_the_scans_excludes_grows_less_than_the_square_of_the_depth() {
    const SHALLOW: u32 = 200;
    const DEEP: u32 = 1_600;
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    fs::create_dir_all(base.join("tree/item")).unwrap();
    let long = vec![b'd'; 200];
    let mut each: Vec<Vec<u8>> = (0..9).map(|i| format!("f{i}.txt").into_bytes()).collect();
    each.push(b"x.log".to_vec());
    for (n, options) in log_rules(&base.join("ignore")).iter().enumerate() {
        let index = logs_left_out(&base.join("tree"), &base.join(format!("i{n}")), options);
        let rules = super::LeftOut::of(&index).unwrap();
        let timed = |levels: u32| {
            let start = Instant::now();
            let mut rels = super::Rels::new(b"item");
            let mut left_out = 0;
            let mut met = |rels: &mut super::Rels<'_>, entry: &Entry| {
                if rels.left_out(entry, |rel| rules.file(rel, &|| false)) {
                    left_out += 1;
                }
            };
            met(&mut rels, &entry_of(dir_entry(b"item", 0, 0)));
            for level in 0..levels {
                met(&mut rels, &entry_of(dir_entry(&long, level, level + 1)));
                for name in &each {
                    met(&mut rels, &file_entry(name, level));
                }
                rels.closed(DirId::new(level));
            }
            rels.closed(DirId::new(levels));
            assert_eq!(left_out, levels, "{options}");
            assert_eq!(rels.len(), 0);
            start.elapsed()
        };
        timed(SHALLOW);
        let (mut shallow, mut deep) = (Duration::MAX, Duration::MAX);
        for round in 1..=30 {
            shallow = shallow.min(timed(SHALLOW));
            deep = deep.min(timed(DEEP));
            // Within the bound, or past twice the bound in every one of ten
            // rounds or more.
            if deep < shallow * 16 || (round >= 10 && deep > shallow * 32) {
                break;
            }
        }
        eprintln!("{options}: {shallow:?} at {SHALLOW} levels, {deep:?} at {DEEP}");
        assert!(
            deep < shallow * 16,
            "{options}: {shallow:?} at {SHALLOW} levels, {deep:?} at {DEEP}"
        );
    }
}

/// The entry of a made-up scan's stream that `event` holds.
fn entry_of(event: ScanEvent) -> Entry {
    match event {
        ScanEvent::Entry(entry) => entry,
        other => panic!("{other:?}"),
    }
}

/// A file entry of a made-up scan's stream, every figure 0.
fn file_entry(name: &[u8], parent: u32) -> Entry {
    Entry {
        kind: Kind::File,
        dir: None,
        ..entry_of(dir_entry(name, parent, parent))
    }
}

/// P5-CORE-35: under the scan's excludes, what a plan's walk keeps for each
/// directory it has listed and not yet read is a name and a parent, not a
/// path: 1,000 directories listed at the bottom of a chain of 400 levels of
/// 200-byte names (paths of 80 KB), each level closed once it is listed,
/// hold no more than at the top of the chain but for the chain itself, a
/// name a level, and the one path built to match a file; a path for each
/// would take 80 MB.
#[test]
fn p5_core_35_a_plan_keeps_a_name_and_a_parent_for_each_directory_it_has_yet_to_read() {
    const LEVELS: u32 = 400;
    const LISTED: u32 = 1_000;
    let long = vec![b'd'; 200];
    let held = |levels: u32| {
        let mut rels = super::Rels::new(b"item");
        assert!(!rels.left_out(&entry_of(dir_entry(b"item", 0, 0)), |_| true));
        for level in 1..=levels {
            let entry = entry_of(dir_entry(&long, level - 1, level));
            assert!(!rels.left_out(&entry, |_| true));
            rels.closed(DirId::new(level - 1));
        }
        let mut matched = Vec::new();
        let file = file_entry(b"a.log", levels);
        assert!(rels.left_out(&file, |path| {
            matched = path.to_vec();
            true
        }));
        for i in 0..LISTED {
            let name = format!("u{i}");
            let entry = entry_of(dir_entry(name.as_bytes(), levels, levels + 1 + i));
            assert!(!rels.left_out(&entry, |_| true));
        }
        assert_eq!(rels.len(), usize::try_from(levels + 1 + LISTED).unwrap());
        (rels.held(), matched)
    };
    let (top, matched) = held(0);
    assert_eq!(matched, b"item/a.log");
    let (bottom, matched) = held(LEVELS);
    let mut path = b"item".to_vec();
    for _ in 0..LEVELS {
        path.push(b'/');
        path.extend_from_slice(&long);
    }
    path.extend_from_slice(b"/a.log");
    assert_eq!(matched, path);
    eprintln!("{top} bytes at the top of the chain, {bottom} at the bottom");
    // A level of the chain takes its name and a slot, a few hundred bytes,
    // and the path its one path's buffer.
    assert!(
        bottom < top + usize::try_from(LEVELS).unwrap() * 1024,
        "{top} bytes at the top of the chain, {bottom} at the bottom"
    );
}

proptest! {
    /// P5-CORE-35: in whatever order a walk delivers a tree's entries (a
    /// directory's in batches between other directories', a directory read
    /// after the one that listed it has closed), a plan's walk under the
    /// scan's excludes matches each file by its path below the scan's root,
    /// and keeps each directory the walk has yet to close and each one
    /// above such a directory, no other.
    #[test]
    fn p5_core_35_each_file_is_matched_by_its_path_in_any_order_of_the_walk(
        shape in prop::collection::vec((any::<u16>(), any::<bool>(), 0usize..4), 1..48),
        order in prop::collection::vec(any::<u16>(), 0..160),
        root in prop::sample::select(vec!["", "proj", "a/b"]),
    ) {
        // Node 0 is the walk's root; each other is a directory or a file in
        // one made before it.
        let long = "d".repeat(200);
        let names = ["a", "b.log", "é", long.as_str()];
        let mut parent = vec![0usize];
        let mut is_dir = vec![true];
        let mut name: Vec<Vec<u8>> = vec![Vec::new()];
        let mut children: Vec<Vec<usize>> = vec![Vec::new()];
        for (n, &(up, dir, pick)) in shape.iter().enumerate() {
            let dirs: Vec<usize> = (0..parent.len()).filter(|&i| is_dir[i]).collect();
            let up = dirs[usize::from(up) % dirs.len()];
            parent.push(up);
            is_dir.push(dir);
            name.push(format!("{}{n}", names[pick]).into_bytes());
            children.push(Vec::new());
            children[up].push(n + 1);
        }
        let path_of = |mut node: usize| {
            let mut names = Vec::new();
            while node != 0 {
                names.push(&name[node][..]);
                node = parent[node];
            }
            let mut path = root.as_bytes().to_vec();
            for name in names.iter().rev() {
                if !path.is_empty() {
                    path.push(b'/');
                }
                path.extend_from_slice(name);
            }
            path
        };
        let id = |node: usize| u32::try_from(node).unwrap();
        let mut rels = super::Rels::new(root.as_bytes());
        prop_assert!(!rels.left_out(&entry_of(dir_entry(b"root", 0, 0)), |_| true));
        // The directories met and not yet closed, each with the next of its
        // entries to deliver.
        let mut open: Vec<(usize, usize)> = vec![(0, 0)];
        let mut turns = order.iter().copied().chain(std::iter::repeat(0));
        let mut files = 0;
        while !open.is_empty() {
            let turn = turns.next().unwrap();
            let at = usize::from(turn) % open.len();
            let (dir, next) = open[at];
            let batch = usize::from(turn >> 8) % 3 + 1;
            let end = children[dir].len().min(next + batch);
            for &node in &children[dir][next..end] {
                if is_dir[node] {
                    let entry = entry_of(dir_entry(&name[node], id(dir), id(node)));
                    prop_assert!(!rels.left_out(&entry, |_| true));
                    open.push((node, 0));
                } else {
                    let entry = file_entry(&name[node], id(dir));
                    let mut seen = Vec::new();
                    let left_out = rels.left_out(&entry, |path| {
                        seen = path.to_vec();
                        path.ends_with(b".log")
                    });
                    prop_assert_eq!(&seen, &path_of(node));
                    prop_assert_eq!(left_out, seen.ends_with(b".log"));
                    files += 1;
                }
            }
            let place = open.iter().position(|&(d, _)| d == dir).unwrap();
            if end == children[dir].len() {
                open.remove(place);
                rels.closed(DirId::new(id(dir)));
            } else {
                open[place].1 = end;
            }
            // Kept: each directory not yet closed and each above one.
            let mut kept = BTreeSet::new();
            for &(mut node, _) in &open {
                while kept.insert(node) && node != 0 {
                    node = parent[node];
                }
            }
            let held: BTreeSet<usize> = rels.dirs.keys().map(|dir| dir.index()).collect();
            prop_assert_eq!(held, kept);
        }
        prop_assert_eq!(files, is_dir.iter().filter(|&&dir| !dir).count());
        prop_assert_eq!(rels.len(), 0);
    }
}

/// The walk of [`super::walked_by`], told the directories the scan did not
/// enter by their paths below `path`, as a test names them: each directory
/// on the way to one numbered as a scan numbers its directories, the
/// walk's root 0.
pub(super) fn walked(
    path: &Path,
    unentered: &std::collections::HashSet<Vec<u8>>,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    held: Option<&std::sync::Arc<duscope_walk::HeldRoot>>,
) -> super::Walked {
    let mut next: Vec<super::Next> = vec![super::Next::new()];
    for below in unentered {
        let names: Vec<&[u8]> = below.split(|&b| b == b'/').collect();
        let mut at = 0;
        for (i, name) in names.iter().enumerate() {
            if i + 1 == names.len() {
                next[at].insert(name.to_vec(), None);
                break;
            }
            let fresh = u32::try_from(next.len()).unwrap();
            match *next[at].entry(name.to_vec()).or_insert(Some(fresh)) {
                Some(id) => {
                    if id == fresh {
                        next.push(super::Next::new());
                    }
                    at = usize::try_from(id).unwrap();
                }
                // Under a directory not entered already.
                None => break,
            }
        }
    }
    let ways = super::Ways {
        root: 0,
        next: Box::new(move |at| {
            next.get(usize::try_from(at).unwrap())
                .cloned()
                .unwrap_or_default()
        }),
    };
    super::walked_by(
        path,
        (!unentered.is_empty()).then_some(&ways),
        None,
        &super::Kept::default(),
        stop,
        held,
    )
}

/// P5-CORE-31: [`super::rows`] as it was, a statement of SQL aggregates for
/// each range of ids in each table: what the tally must still be.
fn rows_by_sql(index: &Index, id: u32, last: u32, skipped: &[super::Unentered]) -> super::Tally {
    let mut ranges = Vec::new();
    let mut from = id;
    for dir in skipped {
        if dir.id >= from && dir.last > dir.id {
            ranges.push((from, dir.id));
            from = dir.last.saturating_add(1);
        }
    }
    if from <= last {
        ranges.push((from, last));
    }
    let mut tally = super::Tally::new();
    for table in ["files", "dirs"] {
        for &(first, end) in &ranges {
            let (n, apparent, allocated, newest, changed, secs, nanos): (
                i64,
                i64,
                i64,
                Option<i64>,
                Option<i64>,
                i64,
                i64,
            ) = index
                .db()
                .query_row(
                    &format!(
                        "SELECT COUNT(*), COALESCE(SUM(apparent), 0), \
                         COALESCE(SUM(allocated), 0), MAX(mtime), MAX(ctime), \
                         COALESCE(SUM(ctime / 1000000000), 0), \
                         COALESCE(SUM(ctime % 1000000000), 0) FROM {table} \
                         WHERE id BETWEEN ?1 AND ?2"
                    ),
                    [first, end],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ))
                    },
                )
                .unwrap();
            let n = u64::try_from(n).unwrap();
            if table == "files" {
                tally.files += n;
            } else {
                tally.dirs += n;
            }
            tally.apparent += u64::try_from(apparent).unwrap();
            tally.allocated += u64::try_from(allocated).unwrap();
            tally.max_mtime_ns = tally.max_mtime_ns.max(newest.unwrap_or(i64::MIN));
            tally.max_ctime_ns = tally.max_ctime_ns.max(changed.unwrap_or(i64::MIN));
            tally.ctime_secs += secs;
            tally.ctime_nanos += nanos;
        }
    }
    tally
}

/// The tally of each directory of an honest scan, and of each with one of
/// its subdirectories or all of them skipped, is the sums the SQL made of
/// its ranges: an empty directory, one of one file, and one of many.
#[test]
fn p5_core_31_a_tally_is_the_sums_of_its_ranges() {
    let env = TestEnv::new();
    // d1 holds d2 (empty) and d3 (one file); d4 holds 300 files and d5
    // with 3; the times differ from row to row.
    let parents = [0, 1, 1, 0, 4];
    let mut files = vec![Made {
        dir: 3,
        blocks: 2,
        share: Sharing::None,
    }];
    for f in 0..300 {
        files.push(Made {
            dir: 4,
            blocks: f % 5,
            share: Sharing::None,
        });
    }
    for _ in 0..3 {
        files.push(Made {
            dir: 5,
            blocks: 1,
            share: Sharing::None,
        });
    }
    let index = made_scan(&env, &parents, &files);
    let db = rusqlite::Connection::open(index.file()).unwrap();
    db.execute_batch(
        "UPDATE files SET mtime = id * 1000000007, ctime = id * 3000000011; \
         UPDATE dirs SET mtime = id * 999999937, ctime = id * 2999999999",
    )
    .unwrap();
    drop(db);
    let index = Index::open(index.file()).unwrap();
    for id in 0..index.len() {
        let node = index.node(id);
        if !node.is_dir() {
            continue;
        }
        let children: Vec<super::Unentered> = index
            .child_dirs(id)
            .into_iter()
            .map(|(child, _)| super::Unentered {
                id: child,
                last: index.node(child).last_id,
            })
            .collect();
        let mut cases = vec![Vec::new(), children.clone()];
        cases.extend(children.iter().map(|child| vec![child.clone()]));
        for skipped in cases {
            assert_eq!(
                super::rows(&index, id, node.last_id, &skipped).unwrap(),
                rows_by_sql(&index, id, node.last_id, &skipped),
                "{id} {skipped:?}"
            );
        }
    }
    assert_eq!(index.failure(), None);
}

/// The tally of a directory whose read of `files` a damaged page ends
/// early fails `IndexCorrupt`, where it tallied the files before it.
#[test]
fn p5_core_31_a_tally_cut_short_fails() {
    let env = TestEnv::new();
    let files: Vec<Made> = (0..600)
        .map(|f| Made {
            dir: 1,
            blocks: f % 3,
            share: Sharing::None,
        })
        .collect();
    let index = made_scan(&env, &[0], &files);
    let (file, last) = (index.file().to_owned(), index.node(1).last_id);
    drop(index);
    let first = cut(&file, "files", 300, last - 1);
    let index = Index::open(&file).unwrap();
    match super::rows(&index, 1, last, &[]) {
        Err(CoreError::IndexCorrupt { message, .. }) => {
            assert!(message.contains(&format!("has id {first},")), "{message}");
        }
        other => panic!("{other:?}"),
    }
}

/// A plan whose read of an item's members a damaged key ends early fails
/// `IndexCorrupt`, where it left the item's later groups out and could
/// price its bytes as freed whole though a link lies outside the plan.
#[test]
fn p5_core_31_a_plan_whose_read_of_an_items_members_is_cut_short_fails() {
    let env = TestEnv::new();
    // 500 inodes of two links each in d1, the last with a third link
    // outside the scan.
    let files: Vec<Made> = (0..1_000)
        .map(|f| Made {
            dir: 1,
            blocks: 1,
            share: Sharing::Link {
                ino: f / 2,
                nlink: if f >= 998 { 3 } else { 2 },
            },
        })
        .collect();
    let index = made_scan(&env, &[0], &files);
    let fresh = || vec![row("trash", Some(0), Some("exact"))];
    let mut planned = fresh();
    super::plan_frees(&index, &[Some(1)], &mut planned, &|| false).unwrap();
    assert_eq!(planned[0].frees_kind, Some("lower_bound"));
    let file = index.file().to_owned();
    drop(index);
    let first = rekey(&file, "shared_members", 300, 990);
    let index = Index::open(&file).unwrap();
    match super::plan_frees(&index, &[Some(1)], &mut fresh(), &|| false) {
        Err(CoreError::IndexCorrupt { message, .. }) => {
            assert!(message.contains("shared_members"), "{first}: {message}");
        }
        other => panic!("{first}: {other:?}"),
    }
}

/// P5-WALK-19: an item that is, or holds, a folder with more than one hard
/// link (as Time Machine links a folder on an HFS+ disk) is refused as
/// `hard_linked_folder`, for the Trash and for a deletion: the folder's
/// other links keep it, so a move frees nothing of it, and a deletion,
/// which empties a folder before it unlinks it, would empty it under every
/// link. A folder of one link beside them is planned as before. Each item
/// is planned alone, as the links of one folder overlap. Linking a folder
/// takes an HFS+ volume; on an image the user attached (mounted without
/// owners) it needs no root.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "links folders on an HFS+ image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_19_macos_a_hard_linked_folder_is_refused() {
    /// Detaches the image mounted at its path.
    struct Detach<'a>(&'a TestEnv, PathBuf);
    impl Drop for Detach<'_> {
        fn drop(&mut self) {
            self.0.hdiutil(&[&"detach", &"-force", &self.1]);
        }
    }
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: needs DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let env = TestEnv::new();
    let work = fs::canonicalize(env.tmp_dir()).unwrap().join("hfs");
    let mount = work.join("mnt");
    fs::create_dir_all(&mount).unwrap();
    let image = work.join("hfs.dmg");
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"64m",
        &"-fs",
        &"Journaled HFS+",
        &"-volname",
        &"DUSCOPE",
        &image,
    ]);
    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
    let attached = Detach(&env, mount.clone());
    let root = mount.join("backups");
    let folder = root.join("b1/data");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("f"), vec![1u8; 100 * 1024]).unwrap();
    for later in ["b2", "b3"] {
        fs::create_dir_all(root.join(later)).unwrap();
        fs::hard_link(&folder, root.join(later).join("data")).unwrap();
    }
    fs::create_dir_all(root.join("plain")).unwrap();
    fs::write(root.join("plain/g"), vec![2u8; 10 * 1024]).unwrap();
    let index = scan_of(&env, &root);
    let caches = Caches::vendored();
    let q = query(&caches);
    for method in [Method::Trash, Method::Permanent] {
        // The link read, its parent, and a later link.
        for path in [folder.clone(), root.join("b1"), root.join("b3/data")] {
            let plan = clean_plan(&[item(path.clone())], &index, &q, method).unwrap();
            let planned = &plan.plan.items[0];
            assert_eq!(
                planned.reason,
                Some("hard_linked_folder"),
                "{method:?} {}",
                path.display()
            );
            assert_eq!(plan.acting_count(), 0, "{method:?} {}", path.display());
            assert_eq!(plan.plan.total_frees_bytes, 0);
        }
        let plan = clean_plan(&[item(root.join("plain"))], &index, &q, method).unwrap();
        assert_eq!(plan.plan.items[0].reason, None, "{method:?}");
        assert_eq!(plan.acting_count(), 1, "{method:?}");
        assert_eq!(plan.plan.total_frees_bytes, blocks(&root.join("plain/g")));
    }
    drop(attached);
}

/// Each figure is held to the item it is for: the items before those with
/// figures, which a command names by path, are held to none, and one wrong
/// figure refuses its own item alone.
#[test]
fn p5_core_28a_each_figure_is_held_to_its_own_item() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    fs::write(root.join("c.bin"), vec![3u8; 70_000]).unwrap();
    fs::write(root.join("d.bin"), vec![4u8; 200_000]).unwrap();
    let caches = Caches::vendored();
    let q = query(&caches);
    let items = ["c.bin", "dir", "d.bin"].map(|name| item(root.join(name)));
    let plan = clean_plan(&items, &index, &q, Method::Trash).unwrap();
    let frees: Vec<u64> = plan
        .plan
        .items
        .iter()
        .map(|item| item.frees_bytes.unwrap())
        .collect();
    // The three free different bytes, so a figure of one is no other's.
    for (a, b) in [(0, 1), (0, 2), (1, 2)] {
        assert!(!within_one_percent(frees[a], frees[b]), "{frees:?}");
    }
    let reasons = |expected: &[Option<u64>]| -> Vec<Option<&str>> {
        let mut plan = plan.clone();
        plan.refuse_unexpected_items(expected);
        plan.plan.items.iter().map(|item| item.reason).collect()
    };
    let wrong = Some(UNEXPECTED);
    let (b, c) = (Some(frees[1]), Some(frees[2]));
    assert_eq!(reasons(&[None, b, c]), [None, None, None]);
    assert_eq!(reasons(&[None, b, Some(1 << 30)]), [None, None, wrong]);
    assert_eq!(reasons(&[None, Some(1 << 30), c]), [None, wrong, None]);
    // Told nothing of any.
    assert_eq!(reasons(&[None, None, None]), [None, None, None]);
}

/// As many figures as items or no telling which is whose: fewer, or more,
/// refuse every item, the ones they would have met among them.
#[test]
fn p5_core_28a_figures_that_are_not_one_an_item_refuse_every_item() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let q = query(&caches);
    let items = [item(root.join("a.bin")), item(root.join("dir"))];
    let plan = clean_plan(&items, &index, &q, Method::Trash).unwrap();
    let frees: Vec<u64> = plan
        .plan
        .items
        .iter()
        .map(|item| item.frees_bytes.unwrap())
        .collect();
    let refused = |expected: &[u64]| {
        let mut plan = plan.clone();
        plan.refuse_unexpected(expected);
        plan.refused_count()
    };
    assert_eq!(refused(&frees), 0);
    assert_eq!(refused(&frees[..1]), 2, "one figure for two items");
    assert_eq!(refused(&[]), 2, "no figure");
    assert_eq!(
        refused(&[frees[0], frees[1], 0]),
        2,
        "three figures for two items"
    );
}

/// One file by two paths is one item, whatever spells them apart: it would
/// move once and count twice. Two hard links of a file are two items, in
/// one folder or in two, and free its bytes once.
#[test]
fn p5_core_28a_two_spellings_of_one_file_are_one_item() {
    let env = TestEnv::new();
    let (root, _) = saved(&env);
    // Three links of one file, two of them in one folder.
    fs::hard_link(root.join("a.bin"), root.join("dir/a-third.bin")).unwrap();
    let index = scan_of(&env, &root);
    let caches = Caches::vendored();
    let q = query(&caches);
    let two = |a: &str, b: &str| {
        clean_plan(
            &[item(root.join(a)), item(root.join(b))],
            &index,
            &q,
            Method::Trash,
        )
    };
    let one = |a: &str, b: &str| match two(a, b) {
        Err(CoreError::CleanOverlap(message)) => message,
        other => panic!("{a} and {b}: {other:?}"),
    };
    assert!(one("dir/b.bin", "dir/./b.bin").ends_with(" is named twice"));
    assert!(one("link", "./link").ends_with(" is named twice"));
    // A volume that compares names without case: the file's name, the name
    // of the folder it is in, and a link's, each in another case.
    if root.join("DIR").exists() {
        for (a, b) in [
            ("dir/b.bin", "dir/B.BIN"),
            ("dir/b.bin", "DIR/b.bin"),
            ("link", "LINK"),
            ("dir/a-third.bin", "dir/A-Third.bin"),
            ("dir/a-third.bin", "DIR/a-third.bin"),
        ] {
            let message = one(a, b);
            assert_eq!(
                message,
                format!(
                    "{} and {} are one file",
                    root.join(a).display(),
                    root.join(b).display()
                )
            );
        }
    }
    // The links of one file, in two folders and in one.
    for (a, b) in [
        ("a.bin", "dir/a-third.bin"),
        ("dir/a-again.bin", "dir/a-third.bin"),
    ] {
        let plan = two(a, b).unwrap();
        assert_eq!(plan.acting_count(), 2, "{a} and {b}");
        // The third link keeps the bytes.
        assert_eq!(plan.plan.total_frees_bytes, 0, "{a} and {b}");
    }
    let all = ["a.bin", "dir/a-again.bin", "dir/a-third.bin"].map(|name| item(root.join(name)));
    let plan = clean_plan(&all, &index, &q, Method::Trash).unwrap();
    assert_eq!(plan.acting_count(), 3);
    assert_eq!(plan.plan.total_frees_bytes, blocks(&root.join("a.bin")));
    // A volume that tells names by case: two files whose names differ in it
    // alone are two items, and two such links of one file are taken for one,
    // as the plan does not ask the volume which it is.
    if !root.join("DIR").exists() {
        fs::write(root.join("dir/B.BIN"), vec![5u8; 4096]).unwrap();
        let plan = two("dir/b.bin", "dir/B.BIN").unwrap();
        assert_eq!(plan.acting_count(), 2);
        fs::hard_link(root.join("a.bin"), root.join("dir/A-THIRD.bin")).unwrap();
        assert!(one("dir/a-third.bin", "dir/A-THIRD.bin").ends_with(" are one file"));
    }
}

/// The flags of an item's row say what may refuse it, a firmlink or a mount
/// point: a row whose flags cannot be read fails the plan, and is not read
/// as one with none.
#[test]
fn p5_core_28a_a_row_whose_flags_cannot_be_read_fails_the_plan() {
    let env = TestEnv::new();
    let (root, index) = saved(&env);
    // The entry read before the damage, and kept: the plan finds the item,
    // and reads its flags from the file.
    let id = index.lookup([&b"dir"[..]]).unwrap();
    let db = rusqlite::Connection::open(index.file()).unwrap();
    let changed = db
        .execute("UPDATE dirs SET flags = -1 WHERE id = ?1", [id])
        .unwrap();
    assert_eq!(changed, 1);
    db.close().unwrap();
    index.db().execute_batch("PRAGMA shrink_memory").unwrap();
    let caches = Caches::vendored();
    let q = query(&caches);
    for method in [Method::Trash, Method::Permanent] {
        match clean_plan(&[item(root.join("dir"))], &index, &q, method) {
            Err(CoreError::IndexCorrupt { .. }) => {}
            other => panic!("{method:?}: {other:?}"),
        }
    }
}

/// The home and the index directory are never moved: each refused as itself,
/// by any path to it, and so is a folder that holds one, inside the scan's
/// root or not, and, in the index directory, whatever lies there. What lies
/// in the home is planned.
#[test]
fn p5_core_28a_the_home_and_the_index_directory_are_refused() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.root()).unwrap();
    let (home, index_dir) = (top.join("home"), top.join("index"));
    assert_eq!(home, fs::canonicalize(env.home()).unwrap());
    fs::write(home.join("kept.txt"), b"mine").unwrap();
    fs::create_dir(home.join("old")).unwrap();
    fs::create_dir_all(index_dir.join("out")).unwrap();
    fs::write(index_dir.join("handle.key"), b"key").unwrap();
    // A name for the home that is a link, as a system that keeps homes on
    // another volume makes.
    let named = top.join("tmp/people/me");
    fs::create_dir(named.parent().unwrap()).unwrap();
    symlink(&home, &named).unwrap();
    let scan = scan_of(&env, &top);
    let scanned = env.tmp_dir().join("index");
    let caches = Caches::vendored();
    let reason = |home: &Path, item_path: &Path, method: Method| {
        let vars = |name: &str| match name {
            "HOME" => Some(home.as_os_str().to_owned()),
            "DUSCOPE_INDEX_DIR" => Some(env.index_dir().into_os_string()),
            _ => None,
        };
        let q = ExplainQuery {
            caches: &caches,
            env: &vars,
        };
        let plan = clean_plan(&[item(item_path.to_owned())], &scan, &q, method).unwrap();
        plan.plan.items[0].reason
    };
    let above = top.parent().unwrap();
    for method in [Method::Trash, Method::Permanent] {
        for (path, expected) in [
            (home.clone(), Some("home")),
            (home.join("old"), None),
            (home.join("kept.txt"), None),
            (index_dir.clone(), Some("index_dir")),
            (index_dir.join("out"), Some("index_dir")),
            (index_dir.join("handle.key"), Some("index_dir")),
            // The directory the plan's own scan was saved in, and one
            // above it.
            (fs::canonicalize(&scanned).unwrap(), Some("index_dir")),
            (top.join("tmp"), Some("index_dir")),
            // Above the scan's root.
            (above.to_owned(), Some("home")),
        ] {
            assert_eq!(
                reason(&env.home(), &path, method),
                expected,
                "{method:?}: {}",
                path.display()
            );
        }
        // The folder that holds the link `HOME` names, and the one it leads
        // to.
        for path in [named.parent().unwrap(), &home] {
            assert_eq!(
                reason(&named, path, method),
                Some("home"),
                "{method:?}: {}",
                path.display()
            );
        }
        // No home, and one that is not in the working directory: none to
        // keep.
        for none in ["", "home"] {
            assert_eq!(reason(Path::new(none), &home, method), None, "{none:?}");
        }
    }
    if top.join("HOME").exists() {
        assert_eq!(
            reason(&env.home(), &top.join("HOME"), Method::Trash),
            Some("home")
        );
    }
}

/// The default index directory is kept whichever one the command uses, once
/// it is there, with the cache folder that holds it.
#[test]
fn p5_core_28a_the_default_index_directory_is_kept_beside_another() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.root()).unwrap();
    let cache = fs::canonicalize(env.xdg_cache_home()).unwrap();
    let scan = scan_of(&env, &top);
    let caches = Caches::vendored();
    let vars = |name: &str| match name {
        "XDG_CACHE_HOME" => Some(env.xdg_cache_home().into_os_string()),
        "DUSCOPE_INDEX_DIR" => Some(env.index_dir().into_os_string()),
        _ => None,
    };
    let q = ExplainQuery {
        caches: &caches,
        env: &vars,
    };
    let reason = |path: &Path| {
        let plan = clean_plan(&[item(path.to_owned())], &scan, &q, Method::Trash).unwrap();
        plan.plan.items[0].reason
    };
    assert_eq!(reason(&cache), None);
    let default = cache.join("duscope");
    fs::create_dir(&default).unwrap();
    assert_eq!(reason(&cache), Some("index_dir"));
    assert_eq!(reason(&default), Some("index_dir"));
    assert_eq!(reason(&top.join("index")), Some("index_dir"));
}

/// The reason of a plan of `path` alone by `method` against `index`, its
/// variables `vars` and no other.
fn reason_of(
    index: &Index,
    vars: &[(&str, &Path)],
    path: &Path,
    method: Method,
) -> Option<&'static str> {
    let caches = Caches::vendored();
    let env = |name: &str| {
        let var = vars.iter().find(|(var, _)| *var == name);
        var.map(|(_, dir)| dir.as_os_str().to_owned())
    };
    let q = ExplainQuery {
        caches: &caches,
        env: &env,
    };
    let plan = clean_plan(&[item(path.to_owned())], index, &q, method)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    plan.plan.items[0].reason
}

/// Every folder passed on the way to the home, or to an index directory, is
/// kept: those that hold a link of it, the middle ones of a chain too, and
/// those that hold what a link leads to. One that `..` leaves again is not,
/// nor is one that holds nothing of the way.
#[test]
fn p5_core_28a_every_folder_on_the_way_to_the_home_is_kept() {
    let env = TestEnv::new();
    let at = fs::canonicalize(env.tmp_dir()).unwrap().join("way");
    for dir in [
        "first",
        "second",
        "third/real/sub",
        "third/other",
        "aside",
        "beside",
    ] {
        fs::create_dir_all(at.join(dir)).unwrap();
    }
    symlink("../second/link", at.join("first/home")).unwrap();
    symlink(at.join("third/real"), at.join("second/link")).unwrap();
    symlink("../aside/../third/real", at.join("first/round")).unwrap();
    symlink("../second/gone", at.join("first/nowhere")).unwrap();
    symlink("loop", at.join("first/loop")).unwrap();
    let scan = scan_of(&env, &at);
    let all = ["first", "second", "third", "third/real", "aside", "beside"];
    for (named, kept) in [
        (
            "first/home",
            &["first", "second", "third", "third/real"][..],
        ),
        ("first/round", &["first", "third", "third/real"]),
        // The folder `..` leaves may go: the home is not in it.
        ("aside/../third/real", &["third", "third/real"]),
        ("third/real", &["third", "third/real"]),
        // A link that leads nowhere, or round: it names the home still.
        ("first/nowhere", &["first", "second"]),
        ("first/loop", &["first"]),
        // No link, and nothing there.
        ("second/gone", &[]),
        ("second/gone/further", &[]),
    ] {
        let named = at.join(named);
        for method in [Method::Trash, Method::Permanent] {
            for (var, reason) in [("HOME", "home"), ("DUSCOPE_INDEX_DIR", "index_dir")] {
                for dir in all {
                    assert_eq!(
                        reason_of(&scan, &[(var, &named)], &at.join(dir), method),
                        kept.contains(&dir).then_some(reason),
                        "{method:?}, {var}={}: {dir}",
                        named.display()
                    );
                }
            }
            // What lies in the home is the person's to clean; what lies in
            // an index directory is not.
            let sub = at.join("third/real/sub");
            let real = at.join("first/home");
            assert_eq!(reason_of(&scan, &[("HOME", &real)], &sub, method), None);
            assert_eq!(
                reason_of(&scan, &[("DUSCOPE_INDEX_DIR", &real)], &sub, method),
                Some("index_dir")
            );
        }
    }
}

/// A home behind a folder this user may not search may be there: the folders
/// passed up to that one are kept, whether a link leads to it or its path
/// does.
#[test]
fn p5_core_28a_a_home_behind_a_closed_folder_is_kept() {
    let env = TestEnv::new();
    if !env.fixtures().unreadable_effective() {
        duscope_testkit::skip("running as root, the mode-000 directory is readable");
        return;
    }
    let at = fs::canonicalize(env.tmp_dir()).unwrap().join("way");
    fs::create_dir_all(at.join("holds/shut/in/home")).unwrap();
    fs::create_dir_all(at.join("first")).unwrap();
    fs::create_dir_all(at.join("beside")).unwrap();
    symlink("../holds/shut/in/home", at.join("first/home")).unwrap();
    let scan = scan_of(&env, &at);
    let shut = |mode: u32| {
        fs::set_permissions(at.join("holds/shut"), fs::Permissions::from_mode(mode)).unwrap();
    };
    shut(0o000);
    let mut reasons = Vec::new();
    for named in ["first/home", "holds/shut/in/home"] {
        for dir in ["first", "holds", "holds/shut", "beside"] {
            let home = at.join(named);
            let reason = reason_of(&scan, &[("HOME", &home)], &at.join(dir), Method::Permanent);
            reasons.push((named, dir, reason));
        }
    }
    shut(0o755);
    assert_eq!(
        reasons,
        [
            ("first/home", "first", Some("home")),
            ("first/home", "holds", Some("home")),
            ("first/home", "holds/shut", Some("home")),
            ("first/home", "beside", None),
            ("holds/shut/in/home", "first", None),
            ("holds/shut/in/home", "holds", Some("home")),
            ("holds/shut/in/home", "holds/shut", Some("home")),
            ("holds/shut/in/home", "beside", None),
        ]
    );
}

/// The device and inode of the entry at `path`.
fn ident(path: &Path) -> (u64, u64) {
    let meta = fs::symlink_metadata(path).unwrap();
    (meta.dev(), meta.ino())
}

/// A kept folder that lies in an item under another name than those on the
/// way to it, as a bind mount gives it, is met by the walk that measures the
/// item, by its device and inode: the item is refused. Nothing but a mount,
/// which only root makes, gives a folder another name, so the sets here hold
/// what one would put in them.
#[test]
fn p5_core_28a_a_kept_folder_met_under_an_item_refuses_it() {
    use std::collections::{HashMap, HashSet};

    use super::{Kept, Ways};

    let env = TestEnv::new();
    let (root, _) = saved(&env);
    fs::create_dir_all(root.join("dir/in/deep")).unwrap();
    fs::create_dir_all(root.join("dir/other")).unwrap();
    let index = scan_of(&env, &root);
    fs::create_dir_all(root.join("new/in/deep")).unwrap();
    let one = |path: &str| HashSet::from([ident(&root.join(path))]);
    let judged = |path: &str, kept: &Kept, method: Method| {
        let item = item(root.join(path));
        let found = super::read_item(&item, method).unwrap();
        let id = index.lookup([path.as_bytes()]);
        super::judged(
            &item,
            &found,
            &index,
            (id, true),
            kept,
            method,
            &std::sync::Arc::default(),
        )
        .unwrap()
        .0
    };
    for method in [Method::Trash, Method::Permanent] {
        // One the scan holds, and one made since.
        for dir in ["dir", "new"] {
            let deep = format!("{dir}/in/deep");
            let homes = Kept {
                home: one(&deep),
                ..Kept::default()
            };
            let on_the_way = Kept {
                index: one(&deep),
                ..Kept::default()
            };
            let index_dirs = Kept {
                index_dirs: one(&deep),
                ..Kept::default()
            };
            assert_eq!(judged(dir, &homes, method), Some("home"), "{dir}");
            assert_eq!(judged(dir, &on_the_way, method), Some("index_dir"), "{dir}");
            assert_eq!(judged(dir, &index_dirs, method), Some("index_dir"), "{dir}");
            assert_eq!(judged(dir, &Kept::default(), method), None, "{dir}");
        }
        // Both under one item, whichever is read first.
        for (home, index) in [("dir/in", "dir/other"), ("dir/other", "dir/in/deep")] {
            let both = Kept {
                home: one(home),
                index: one(index),
                ..Kept::default()
            };
            assert_eq!(judged("dir", &both, method), Some("home"), "{home}");
        }
    }
    // In what the scan's excludes left out, which the walk passes over.
    let ways = Ways {
        root: 0,
        next: Box::new(|_| HashMap::from([(b"in".to_vec(), None)])),
    };
    let walk = |kept: &Kept| {
        super::walked_by(
            &root.join("dir"),
            Some(&ways),
            None,
            kept,
            &std::sync::Arc::default(),
            None,
        )
    };
    for left_out in ["dir/in", "dir/in/deep"] {
        let kept = Kept {
            home: one(left_out),
            ..Kept::default()
        };
        assert_eq!(walk(&kept).holds, Some("home"), "{left_out}");
    }
    assert_eq!(walk(&Kept::default()).holds, None);
}

/// The walk gives each folder the device and inode `stat` does, which the
/// comparison of the two stands on.
#[test]
fn p5_core_28a_the_walk_and_stat_give_a_folder_one_identity() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    let dirs = ["", "a", "a/b", "a/b/c", "d"].map(|dir| root.join(dir));
    for dir in &dirs {
        fs::create_dir_all(dir).unwrap();
    }
    let mut walked = Vec::new();
    walk(&root, &WalkOptions::default(), |event| {
        if let ScanEvent::Entry(entry) = event {
            walked.push((entry.dev, entry.ino));
        }
    })
    .unwrap();
    walked.sort_unstable();
    let mut stated: Vec<_> = dirs.iter().map(|dir| ident(dir)).collect();
    stated.sort_unstable();
    assert_eq!(walked, stated);
}

/// A folder called `scans` that a saved scan was copied into makes the one
/// above it an index directory only where a key lies beside it. Without one
/// the plan keeps the scan it is made from and the folder that holds it, and
/// the person's other files there are theirs to clean.
#[test]
fn p5_core_28a_a_folder_called_scans_is_no_index_directory_without_a_key() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("top");
    let scans = top.join("stuff/scans");
    fs::create_dir_all(&scans).unwrap();
    let files = [top.join("stuff/other.txt"), scans.join("notes.txt")];
    for file in &files {
        fs::write(file, b"mine").unwrap();
    }
    let scan = scan_of(&env, &top);
    let copy = scans.join("copy.db");
    fs::copy(scan.file(), &copy).unwrap();
    let again = top.join("again.db");
    fs::hard_link(&copy, &again).unwrap();
    let scan = Index::open(&copy).unwrap();
    let reason = |path: &Path| reason_of(&scan, &[], path, Method::Trash);
    for kept in [&top.join("stuff"), &scans, &copy, &again] {
        assert_eq!(reason(kept), Some("index_dir"), "{}", kept.display());
    }
    for file in &files {
        assert_eq!(reason(file), None, "{}", file.display());
    }
    fs::write(top.join("stuff/handle.key"), b"key").unwrap();
    for file in &files {
        assert_eq!(reason(file), Some("index_dir"), "{}", file.display());
    }
}

/// A folder beside the home, one beside the index directory and one in the
/// home are planned, by either method: what is kept is the way to the two,
/// not what lies along it.
#[test]
fn p5_core_28a_what_lies_beside_the_home_is_planned() {
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("top");
    for dir in [
        "people/me/old/deep",
        "people/you/files",
        "people/me/.cache/duscope/scans",
        "people/me/.cache/other/files",
        "data/index/scans",
        "data/other/files",
    ] {
        fs::create_dir_all(top.join(dir)).unwrap();
    }
    fs::write(top.join("people/me/old/deep/a.bin"), vec![1u8; 9000]).unwrap();
    let scan = scan_of(&env, &top);
    let (home, cache) = (top.join("people/me"), top.join("people/me/.cache"));
    let index = top.join("data/index");
    let vars: [(&str, &Path); 3] = [
        ("HOME", &home),
        ("XDG_CACHE_HOME", &cache),
        ("DUSCOPE_INDEX_DIR", &index),
    ];
    for method in [Method::Trash, Method::Permanent] {
        for free in [
            "people/you",
            "people/me/old",
            "people/me/old/deep/a.bin",
            "people/me/.cache/other",
            "data/other",
        ] {
            assert_eq!(
                reason_of(&scan, &vars, &top.join(free), method),
                None,
                "{method:?}: {free}"
            );
        }
        for (kept, reason) in [
            ("people", "home"),
            ("people/me", "home"),
            ("people/me/.cache", "index_dir"),
            ("data", "index_dir"),
        ] {
            assert_eq!(
                reason_of(&scan, &vars, &top.join(kept), method),
                Some(reason),
                "{method:?}: {kept}"
            );
        }
    }
}

/// A home that cannot be read, for another reason than that it is not there
/// or not this user's to reach, may be in an item: the plan fails, and says
/// which folder it could not read, and what names it. So for an index
/// directory.
#[test]
fn p5_core_28a_a_home_that_cannot_be_read_fails_the_plan() {
    use super::{KeptBy, KeptUnread};

    let env = TestEnv::new();
    let (root, index) = saved(&env);
    let caches = Caches::vendored();
    let planned = |var: &str, dir: PathBuf| {
        let vars = |name: &str| (name == var).then(|| dir.clone().into_os_string());
        let q = ExplainQuery {
            caches: &caches,
            env: &vars,
        };
        clean_plan(&[item(root.join("dir"))], &index, &q, Method::Trash).map(|plan| {
            let item = &plan.plan.items[0];
            (item.action, item.reason)
        })
    };
    // A name longer than the system looks up.
    let long = env.home().join("h".repeat(300));
    for (var, by, says) in [
        ("HOME", KeptBy::Home, "to the home, which HOME names,"),
        (
            "XDG_CACHE_HOME",
            KeptBy::CacheHome,
            "to the default index directory, under XDG_CACHE_HOME or HOME,",
        ),
        (
            "DUSCOPE_INDEX_DIR",
            KeptBy::IndexDir,
            "to the index directory, which --index-dir, DUSCOPE_INDEX_DIR or the configuration \
             names,",
        ),
    ] {
        let Err(error) = planned(var, long.clone()) else {
            panic!("{var}: planned");
        };
        assert_eq!(KeptUnread::of(&error).unwrap().by, by);
        let text = error.to_string();
        let named = fs::canonicalize(env.home()).unwrap();
        let named = named.join(long.file_name().unwrap());
        assert!(
            text.starts_with(&format!("cannot read {}: ", named.display())),
            "{text}"
        );
        assert!(text.contains(says), "{text}");
    }
    // One that is not there is in no item, and keeps nothing: neither the
    // folder it would be in, nor the plan from being made.
    for var in ["HOME", "XDG_CACHE_HOME", "DUSCOPE_INDEX_DIR"] {
        for gone in ["gone", "dir/gone", "dir/b.bin/gone", "gone/../gone"] {
            assert_eq!(
                planned(var, root.join(gone)).unwrap(),
                ("trash", None),
                "{var}: {gone}"
            );
        }
    }
}
