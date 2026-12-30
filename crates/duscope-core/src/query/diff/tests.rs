//! P2-QRY-06: `diff` on trees in memory.

use std::path::PathBuf;

use duscope_testkit::TestEnv;
use duscope_walk::{Attrs, MemProvider, WalkOptions, walk_with};
use proptest::prelude::*;

use super::{DEFAULT_MIN_DELTA, DiffQuery, diff};
use crate::arena::Arena;
use crate::envelope::{DiffEntry, DiffTotals};
use crate::query::tests::{
    BROOM, Beside, CHAIN_ROOT, DEEP, DEEP_GROWTH, NamesRead, SIDED, broom_tree, chain_entry,
    chains, grown, in_a_child, measurable, measuring, opened, sided_bound, sided_path, sided_tree,
    written,
};
use crate::query::{ArenaView, Page, SizeKind, Subtree};
use crate::rollup::{RollUp, roll_up};

const MIB: u64 = 1 << 20;
/// A MiB, as a delta.
const DELTA_MIB: i64 = 1 << 20;

fn scan(tree: &MemProvider) -> (Arena, RollUp) {
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(tree, tree.root_path(), &WalkOptions::default(), |e| {
        arena.push(e).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

fn query() -> DiffQuery {
    DiffQuery {
        min_delta: DEFAULT_MIN_DELTA,
        depth: None,
        size: SizeKind::Apparent,
        limit: None,
    }
}

fn run(old: &MemProvider, new: &MemProvider, q: &DiffQuery) -> (Page<DiffEntry>, DiffTotals) {
    let (oa, or) = scan(old);
    let (na, nr) = scan(new);
    let ov = ArenaView::new(&oa, &or, old.root_path().to_owned());
    let nv = ArenaView::new(&na, &nr, new.root_path().to_owned());
    diff(&ov, &nv, q)
}

/// Each row: its path under /r, its change, its delta.
fn rows(page: &Page<DiffEntry>) -> Vec<(String, &'static str, i64)> {
    page.entries
        .iter()
        .map(|e| {
            (
                e.path.strip_prefix("/r/").unwrap_or(&e.path).to_owned(),
                e.change,
                e.delta_bytes,
            )
        })
        .collect()
}

fn tree() -> MemProvider {
    let mut tree = MemProvider::new("/r");
    tree.file("docs/a.txt", 3 * MIB)
        .file("docs/b.txt", 5 * MIB)
        .file("docs/tiny.txt", 1_000)
        .file("old/x/1.bin", MIB)
        .file("old/x/2.bin", MIB)
        .file("photos/p.jpg", 4 * MIB)
        .file("thing", 10);
    tree
}

#[test]
fn p2_qry_06_an_unchanged_tree_diffs_to_nothing() {
    let (page, totals) = run(&tree(), &tree(), &query());
    assert!(page.entries.is_empty());
    assert_eq!(totals.net_bytes, 0);
    assert_eq!(
        (
            totals.added_count,
            totals.removed_count,
            totals.changed_count
        ),
        (0, 0, 0)
    );
}

#[test]
fn p2_qry_06_a_scripted_change_set() {
    let old = tree();
    let mut new = MemProvider::new("/r");
    new.file("docs/a.txt", 5 * MIB) // grown by 2 MiB
        .file("docs/b.txt", 2 * MIB) // shrunk by 3 MiB
        .file("docs/tiny.txt", 2_000) // grown below --min-delta
        .file("docs/new.txt", 7 * MIB) // created
        .file("pictures/p.jpg", 4 * MIB) // photos/ renamed
        .file("thing/inside", 20) // a file become a directory
        .link("docs/again.txt", "a.txt"); // a symbolic link, of 5 bytes
    // old/ deleted, two files and a directory in it.
    let (page, totals) = run(&old, &new, &query());
    assert_eq!(
        rows(&page),
        [
            ("docs/new.txt".to_owned(), "added", 7 * DELTA_MIB),
            // Equal changes by path.
            ("photos".to_owned(), "removed", -4 * DELTA_MIB),
            ("pictures".to_owned(), "added", 4 * DELTA_MIB),
            ("docs/b.txt".to_owned(), "shrunk", -3 * DELTA_MIB),
            ("docs/a.txt".to_owned(), "grown", 2 * DELTA_MIB),
            ("old".to_owned(), "removed", -2 * DELTA_MIB),
            ("thing".to_owned(), "kind_changed", 10),
            ("docs/again.txt".to_owned(), "added", 5),
        ]
    );
    let old_row = page.entries.iter().find(|e| e.path == "/r/old").unwrap();
    // old/, old/x/ and its two files.
    assert_eq!(old_row.collapsed_count, Some(4));
    assert_eq!(old_row.new_bytes, None);
    // The tiny growth is counted though no row shows it.
    assert_eq!(totals.changed_count, 3);
    assert_eq!(totals.added_bytes, 11 * MIB + 20 + 5);
}

#[test]
fn p2_qry_06_depth_attributes_deeper_changes_to_the_directory_at_it() {
    let old = tree();
    let mut new = tree();
    new.file("docs/c.txt", 2 * MIB)
        .file("photos/deeper/q.jpg", 3 * MIB);
    let q = DiffQuery {
        depth: Some(1),
        ..query()
    };
    let (page, _) = run(&old, &new, &q);
    assert_eq!(
        rows(&page),
        [
            ("photos".to_owned(), "grown", 3 * DELTA_MIB),
            ("docs".to_owned(), "grown", 2 * DELTA_MIB),
        ]
    );
    // The totals still count what was added beneath.
    let (_, totals) = run(&old, &new, &q);
    assert_eq!(totals.added_count, 3);
    assert_eq!(totals.added_bytes, 5 * MIB);
    // --depth 0: the root, whole.
    let root = DiffQuery {
        depth: Some(0),
        ..query()
    };
    let (page, _) = run(&old, &new, &root);
    assert_eq!(rows(&page), [("/r".to_owned(), "grown", 5 * DELTA_MIB)]);
    // Without --depth, the files themselves.
    let (page, _) = run(&old, &new, &query());
    assert_eq!(
        rows(&page),
        [
            ("photos/deeper".to_owned(), "added", 3 * DELTA_MIB),
            ("docs/c.txt".to_owned(), "added", 2 * DELTA_MIB),
        ]
    );
}

#[test]
fn p2_qry_06_limit_keeps_the_largest_and_counts_all() {
    let old = tree();
    let mut new = tree();
    new.file("a.bin", MIB)
        .file("b.bin", 2 * MIB)
        .file("c.bin", 2 * MIB);
    let q = DiffQuery {
        limit: Some(2),
        ..query()
    };
    let (page, _) = run(&old, &new, &q);
    // Equal changes by path.
    assert_eq!(
        rows(&page),
        [
            ("b.bin".to_owned(), "added", 2 * DELTA_MIB),
            ("c.bin".to_owned(), "added", 2 * DELTA_MIB),
        ]
    );
    assert_eq!(page.total_count, 3);
    assert!(page.truncated);
}

#[test]
fn p2_qry_06_roots_that_are_files_compare_as_files() {
    let mut old = MemProvider::new("/r");
    old.file("big.iso", MIB);
    let (oa, or) = scan(&old);
    let mut new = MemProvider::new("/r");
    new.file("big.iso", 3 * MIB);
    let (na, nr) = scan(&new);
    let ov = ArenaView::new(&oa, &or, "/r".into());
    let nv = ArenaView::new(&na, &nr, "/r".into());
    // big.iso, alone, as --under would read it.
    let old_file = Subtree::new(&ov, 1);
    let new_file = Subtree::new(&nv, 1);
    let (page, _) = diff(&old_file, &new_file, &query());
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].change, "grown");
    assert_eq!(page.entries[0].delta_bytes, 2 * DELTA_MIB);
}

/// P5-SEC-19: `diff --limit 5` of two scans of a chain of 800
/// directories of 200-byte names, between which every level gained an
/// empty file, holds the paths of the five rows it lists, not one for each
/// of the 801 changes it found: measured from outside, in a child process.
#[test]
fn p5_sec_19_diff_holds_the_paths_of_the_rows_it_lists() {
    if !measurable() {
        return;
    }
    let env = TestEnv::new();
    let scans = env.tmp_dir().join("scans");
    chains(&scans.join("old"), Beside::Nothing);
    chains(&scans.join("new"), Beside::File);
    in_a_child(
        &env,
        "query::diff::tests::p5_sec_19_diff_in_a_child_process",
        &scans,
    );
}

#[test]
#[ignore = "run in a child process by p5_sec_19_diff_holds_the_paths_of_the_rows_it_lists"]
fn p5_sec_19_diff_in_a_child_process() {
    let Some(scans) = measuring("query::diff::tests::p5_sec_19_diff_in_a_child_process") else {
        return;
    };
    let q = DiffQuery {
        limit: Some(5),
        ..query()
    };
    let (old, new) = (scans.join("old"), scans.join("new"));
    diff(&opened(&old, "warm"), &opened(&new, "warm"), &q);
    let (old, new) = (opened(&old, "deep"), opened(&new, "deep"));
    let ((page, totals), grew) = grown(|| diff(&old, &new, &q));
    assert_eq!(page.total_count, u64::from(DEEP.0) + 1);
    assert_eq!(page.entries.len(), 5);
    assert_eq!(totals.added_count, u64::from(DEEP.0) + 1);
    // Equal changes by path: the deepest file first.
    let deepest = "/t".len() + usize::try_from(DEEP.0).unwrap() * (DEEP.1 + 1) + 2;
    assert_eq!(page.entries[0].path.len(), deepest);
    eprintln!("diff raised the peak by {grew} bytes");
    assert!(grew < DEEP_GROWTH, "diff raised the peak by {grew} bytes");
}

/// P5-SEC-19: a change `diff` holds, with a limit for each one ranked
/// first so far and with none for every one, takes 40 bytes, as before
/// changes were ranked: the directory a removed entry is placed under
/// fits beside its other fields.
#[test]
fn p5_sec_19_a_change_takes_40_bytes() {
    assert_eq!(std::mem::size_of::<super::Change>(), 40);
}

/// A saved scan, written under `scans` as `which`, of 100 directories
/// `d000`, … below [`CHAIN_ROOT`], each of `files` files of 4 KiB,
/// `f00000`, ….
fn wide(scans: &std::path::Path, which: &str, files: u32) {
    let mut events = vec![chain_entry(b"t", 0, Some(0), 0)];
    for dir in 0..100 {
        events.push(chain_entry(
            format!("d{dir:03}").as_bytes(),
            0,
            Some(dir + 1),
            0,
        ));
        for file in 0..files {
            let name = format!("f{file:05}");
            events.push(chain_entry(name.as_bytes(), dir + 1, None, 4096));
        }
    }
    written(&scans.join(which), events);
}

/// The files in each directory of the [`wide`] scan the child below
/// reads: 100,000 files in all.
const WIDE: u32 = 1_000;

/// P5-SEC-19: `diff` with no limit, of a scan of 100 empty directories
/// and one of 100,000 files of one size in them, holds each change and
/// its path, as many as it lists, and nothing to rank them by: each
/// change listed takes its 40 bytes, the 16 of its path's place, its
/// path's bytes, and its row. Measured from outside, in a child process,
/// it raised the peak by 42.2 to 43.0 MiB in three debug runs on macOS;
/// ranking the changes as a limit does, which holds each one's key and
/// place in the ranking beside it, raised it by 56.8 to 58.7 MiB.
#[test]
fn p5_sec_19_diff_with_no_limit_holds_each_change_and_its_path() {
    if !measurable() {
        return;
    }
    let env = TestEnv::new();
    let scans = env.tmp_dir().join("scans");
    wide(&scans, "warm-old", 0);
    wide(&scans, "warm-new", 2);
    wide(&scans, "old", 0);
    wide(&scans, "new", WIDE);
    in_a_child(
        &env,
        "query::diff::tests::p5_sec_19_diff_of_wide_ties_in_a_child_process",
        &scans,
    );
}

#[test]
#[ignore = "run in a child process by p5_sec_19_diff_with_no_limit_holds_each_change_and_its_path"]
fn p5_sec_19_diff_of_wide_ties_in_a_child_process() {
    let Some(scans) =
        measuring("query::diff::tests::p5_sec_19_diff_of_wide_ties_in_a_child_process")
    else {
        return;
    };
    let q = DiffQuery {
        min_delta: 0,
        ..query()
    };
    diff(&opened(&scans, "warm-old"), &opened(&scans, "warm-new"), &q);
    let (old, new) = (opened(&scans, "old"), opened(&scans, "new"));
    let ((page, totals), grew) = grown(|| diff(&old, &new, &q));
    let files = u64::from(WIDE) * 100;
    assert_eq!(totals.added_count, files);
    assert_eq!(page.total_count, files);
    assert_eq!(page.entries.len(), usize::try_from(files).unwrap());
    // Changes of one size, by path.
    assert_eq!(page.entries[0].path, format!("{CHAIN_ROOT}/d000/f00000"));
    assert_eq!(page.entries[1].path, format!("{CHAIN_ROOT}/d000/f00001"));
    assert_eq!(page.entries[1000].path, format!("{CHAIN_ROOT}/d001/f00000"));
    eprintln!("diff raised the peak by {grew} bytes");
    assert!(grew < WIDE_GROWTH, "diff raised the peak by {grew} bytes");
}

/// P5-SEC-19: `diff --limit 5` of a scan of 100 empty directories and one
/// of 300,000 files of one size in them, whose changes all tie with the
/// fifth, holds each of them once, beside
/// the five ranked first, without a path, to place them. Measured from
/// outside, in a child process, it raised the peak by 30.0 to 31.2 MiB in
/// three debug runs on macOS; with the tied changes copied into the list
/// before they were placed, by 64.5 to 65.8 MiB.
#[test]
fn p5_sec_19_diff_of_wide_ties_under_a_limit_holds_each_tie_once() {
    if !measurable() {
        return;
    }
    let env = TestEnv::new();
    let scans = env.tmp_dir().join("scans");
    wide(&scans, "warm-old", 0);
    wide(&scans, "warm-new", 2);
    wide(&scans, "old", 0);
    wide(&scans, "new", WIDER);
    in_a_child(
        &env,
        "query::diff::tests::p5_sec_19_diff_of_wide_ties_limited_in_a_child_process",
        &scans,
    );
}

#[test]
#[ignore = "run in a child process by p5_sec_19_diff_of_wide_ties_under_a_limit_holds_each_tie_once"]
fn p5_sec_19_diff_of_wide_ties_limited_in_a_child_process() {
    let Some(scans) =
        measuring("query::diff::tests::p5_sec_19_diff_of_wide_ties_limited_in_a_child_process")
    else {
        return;
    };
    let q = DiffQuery {
        min_delta: 0,
        limit: Some(5),
        ..query()
    };
    diff(&opened(&scans, "warm-old"), &opened(&scans, "warm-new"), &q);
    let (old, new) = (opened(&scans, "old"), opened(&scans, "new"));
    let ((page, _), grew) = grown(|| diff(&old, &new, &q));
    assert_eq!(page.total_count, u64::from(WIDER) * 100);
    let paths: Vec<&str> = page.entries.iter().map(|e| e.path.as_str()).collect();
    let first: Vec<String> = (0..5)
        .map(|f| format!("{CHAIN_ROOT}/d000/f{f:05}"))
        .collect();
    assert_eq!(paths, first);
    eprintln!("diff --limit 5 raised the peak by {grew} bytes");
    assert!(
        grew < WIDE_LIMITED_GROWTH,
        "diff --limit 5 raised the peak by {grew} bytes"
    );
}

/// The files in each directory of the [`wide`] scan the child above
/// reads: 300,000 files in all.
const WIDER: u32 = 3_000;

/// The most [`p5_sec_19_diff_of_wide_ties_limited_in_a_child_process`]
/// may raise its peak by: between what it holds and what a copy of the
/// tied changes would.
const WIDE_LIMITED_GROWTH: u64 = 48 << 20;

/// The most [`p5_sec_19_diff_of_wide_ties_in_a_child_process`] may raise
/// its peak by: between what it holds and what a ranking would.
const WIDE_GROWTH: u64 = 52 << 20;

/// A tree of the paths `picks` name under `root`, each a file under up to
/// three directories whose names sort apart once a `/` follows them, of a
/// size from a few: changes of equal size, which paths order.
fn changes_tree(root: &str, picks: &[(Vec<u8>, u8, u8)]) -> MemProvider {
    const DIRS: [&str; 5] = ["a", "a.b", "a-b", "a b", "b"];
    const FILES: [&str; 5] = ["a.c", "f", "f.x", "f-x", "g"];
    let mut tree = MemProvider::new(root);
    for (dirs, file, size) in picks {
        let mut path: Vec<&str> = dirs
            .iter()
            .map(|&d| DIRS[usize::from(d) % DIRS.len()])
            .collect();
        path.push(FILES[usize::from(*file) % FILES.len()]);
        tree.file(path.join("/"), MIB * u64::from(size % 3));
    }
    tree
}

/// Each row's delta and path.
fn ranked_rows(page: &Page<DiffEntry>) -> Vec<(i64, String)> {
    page.entries
        .iter()
        .map(|e| (e.delta_bytes, e.path.clone()))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// P5-SEC-19: under a limit, `diff`, which holds a path for at
    /// most as many changes as the limit, lists the changes the whole list
    /// gives first, in its order; and the whole list is ranked largest
    /// change first, path among equals, for random trees with many equal
    /// changes, of one root or of two.
    #[test]
    fn p5_sec_19_a_limits_diff_lists_what_the_whole_list_lists_first(
        old in prop::collection::vec(
            (prop::collection::vec(any::<u8>(), 0..4), any::<u8>(), any::<u8>()),
            0..20,
        ),
        new in prop::collection::vec(
            (prop::collection::vec(any::<u8>(), 0..4), any::<u8>(), any::<u8>()),
            0..20,
        ),
        two_roots in any::<bool>(),
    ) {
        let old = changes_tree("/r", &old);
        let new = changes_tree(if two_roots { "/s" } else { "/r" }, &new);
        let q = DiffQuery { min_delta: 1, ..query() };
        let (whole, totals) = run(&old, &new, &q);
        let rows = ranked_rows(&whole);
        let mut sorted = rows.clone();
        sorted.sort_by(|a, b| b.0.unsigned_abs().cmp(&a.0.unsigned_abs()).then_with(|| a.1.cmp(&b.1)));
        prop_assert_eq!(&rows, &sorted);
        prop_assert_eq!(whole.total_count, rows.len() as u64);
        for limit in 0..=rows.len() + 1 {
            let (page, at_limit) = run(&old, &new, &DiffQuery { limit: Some(limit), ..q.clone() });
            prop_assert_eq!(&ranked_rows(&page)[..], &rows[..limit.min(rows.len())]);
            prop_assert_eq!(page.total_count, whole.total_count);
            prop_assert_eq!(page.truncated, limit < rows.len());
            prop_assert_eq!(&at_limit, &totals);
        }
    }
}

/// Names a damaged scan may hold, beside those a file system gives.
const ODD_NAMES: [&[u8]; 8] = [b"a", b"", b"a/b", b"ab", b"a b", b"/", b"b", b"a."];

/// A scan of the entries `picks` name, each a file or a directory of one
/// of [`ODD_NAMES`] in a directory made before it, the files of a size
/// from a few; below a directory `x` of the root when `in_x`.
fn odd_scan(picks: &[(u8, u8, bool, u8)], in_x: bool) -> (Arena, RollUp) {
    let mut arena = Arena::new(Attrs::Basic);
    arena.push(chain_entry(b"t", 0, Some(0), 0)).unwrap();
    let mut dirs = vec![0u32];
    if in_x {
        arena.push(chain_entry(b"x", 0, Some(1), 0)).unwrap();
        dirs = vec![1];
    }
    let mut next = dirs[0] + 1;
    for &(parent, name, is_dir, size) in picks {
        let parent = dirs[usize::from(parent) % dirs.len()];
        let name = ODD_NAMES[usize::from(name) % ODD_NAMES.len()];
        if is_dir {
            arena
                .push(chain_entry(name, parent, Some(next), 0))
                .unwrap();
            dirs.push(next);
            next += 1;
        } else {
            let bytes = u64::from(size % 3 + 1) * 4096;
            arena.push(chain_entry(name, parent, None, bytes)).unwrap();
        }
    }
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// P5-SEC-19: under a limit, `diff` lists the changes the whole list
    /// lists first, in its order, for scans of names only a damaged scan
    /// holds (empty, holding a `/`, or twice in a directory), the old one
    /// read below its directory `x` ([`Subtree`]), and the new one a scan of
    /// `x` alone.
    #[test]
    fn p5_sec_19_a_limits_diff_of_odd_names_lists_what_the_whole_list_lists_first(
        old in prop::collection::vec((any::<u8>(), any::<u8>(), any::<bool>(), any::<u8>()), 0..16),
        new in prop::collection::vec((any::<u8>(), any::<u8>(), any::<bool>(), any::<u8>()), 0..16),
    ) {
        let (old_arena, old_rollup) = odd_scan(&old, true);
        let (new_arena, new_rollup) = odd_scan(&new, false);
        let whole_old = ArenaView::new(&old_arena, &old_rollup, PathBuf::from(CHAIN_ROOT));
        let old = Subtree::new(&whole_old, 1);
        let new = ArenaView::new(&new_arena, &new_rollup, PathBuf::from(format!("{CHAIN_ROOT}/x")));
        let q = DiffQuery { min_delta: 1, ..query() };
        let (whole, _) = diff(&old, &new, &q);
        let rows = |page: &Page<DiffEntry>| -> Vec<(Vec<u8>, &'static str)> {
            page.entries.iter().map(|e| (e.path_bytes.clone(), e.change)).collect()
        };
        let all = rows(&whole);
        for limit in 0..=all.len() + 1 {
            let (page, _) = diff(&old, &new, &DiffQuery { limit: Some(limit), ..q.clone() });
            prop_assert_eq!(&rows(&page)[..], &all[..limit.min(all.len())], "limit {}", limit);
        }
    }
}

/// P5-SEC-19: below a directory of an empty name, which only a damaged
/// scan holds, a file removed from the old scan, read below its directory
/// `x`, and one of its size added in the new scan of `x` are listed in the
/// order of their paths, under a limit as in the whole list: the empty name
/// leaves a name of each undecided, so both paths are spelled whole, the
/// removed file's as its names below `x` joined (`b`), after the added
/// one's (`a`).
#[test]
fn p5_sec_19_diff_orders_a_change_below_an_empty_name_by_its_path() {
    // ODD_NAMES: 0 is `a`, 1 the empty name, 6 `b`.
    let (old_arena, old_rollup) = odd_scan(&[(0, 1, true, 0), (1, 6, false, 0)], true);
    let (new_arena, new_rollup) = odd_scan(&[(0, 1, true, 0), (1, 0, false, 0)], false);
    let whole_old = ArenaView::new(&old_arena, &old_rollup, PathBuf::from(CHAIN_ROOT));
    let old = Subtree::new(&whole_old, 1);
    let new = ArenaView::new(
        &new_arena,
        &new_rollup,
        PathBuf::from(format!("{CHAIN_ROOT}/x")),
    );
    let q = DiffQuery {
        min_delta: 1,
        ..query()
    };
    let rows = |limit| -> Vec<(&'static str, Vec<u8>)> {
        let (page, _) = diff(&old, &new, &DiffQuery { limit, ..q.clone() });
        page.entries
            .iter()
            .filter(|e| e.kind == "file")
            .map(|e| (e.change, e.path_bytes.clone()))
            .collect()
    };
    let all = rows(None);
    let changes: Vec<&str> = all.iter().map(|(change, _)| *change).collect();
    assert_eq!(changes, ["added", "removed"], "{all:?}");
    assert!(all[0].1 < all[1].1, "{all:?}");
    for limit in 1..=4 {
        let page = rows(Some(limit));
        assert_eq!(&page[..], &all[..page.len()], "limit {limit}");
    }
}

/// P5-SEC-19: `diff --limit 5` of a chain of 100 directories against the
/// same chain with 1,000 files added at its bottom, each larger than the
/// one the walk found before it, reads no more names than with the files
/// each smaller: it spells the paths of the rows it lists, not one for
/// each change that ranks among the first five when it is found (a path
/// of 101 names for each of the 1,000).
#[test]
fn p5_sec_19_diff_spells_no_path_for_each_change_that_ranks_first_when_found() {
    let (levels, name, files) = BROOM;
    let empty = broom_tree(levels, name, 0, true);
    let (old_arena, old_rollup) = scan(&empty);
    let old = ArenaView::new(&old_arena, &old_rollup, PathBuf::from(CHAIN_ROOT));
    let read = |rising| {
        let tree = broom_tree(levels, name, files, rising);
        let (arena, rollup) = scan(&tree);
        let new = ArenaView::new(&arena, &rollup, PathBuf::from(CHAIN_ROOT));
        let (old, new) = (NamesRead::new(&old), NamesRead::new(&new));
        let q = DiffQuery {
            limit: Some(5),
            ..query()
        };
        let (page, totals) = diff(&old, &new, &q);
        assert_eq!(totals.added_count, files as u64);
        assert_eq!(page.entries.len(), 5);
        let largest = if rising { files - 1 } else { 0 };
        assert_eq!(page.entries[0].name, format!("f{largest:06}"));
        old.take() + new.take()
    };
    let (rising, falling) = (read(true), read(false));
    eprintln!("names read, sizes rising {rising}, falling {falling}");
    assert!(
        rising <= falling + levels + 1,
        "{rising} names read against {falling}"
    );
    // And at most the names the walk reads, each child's of each
    // directory both scans hold (the chain's 100 in each, and the 1,000
    // files), and the paths of the five rows listed, a path's 101 names
    // and the row's own name each, and one to spare for each. A path
    // spelled for each change found is 101,000 more.
    let walk = 2 * levels + files;
    let bound = walk + 5 * (levels + 3);
    for (names, what) in [(rising, "rising"), (falling, "falling")] {
        assert!(
            names <= bound,
            "{what}: diff read {names} names, more than {bound}"
        );
    }
}

/// Two scans of a chain of 100 directories of 20-byte names below
/// [`CHAIN_ROOT`], at whose bottom the old scan holds the files `f000000`,
/// `f000002`, … and the new one `f000001`, `f000003`, … (`files` in all),
/// each of one block: changes of one size, `removed` and `added` in turn in
/// path order.
fn tied_changes(files: usize) -> (MemProvider, MemProvider) {
    let (levels, name, _) = BROOM;
    let chain = vec!["d".repeat(name); levels].join("/");
    let mut old = MemProvider::new(CHAIN_ROOT);
    let mut new = MemProvider::new(CHAIN_ROOT);
    old.dir(&chain);
    new.dir(&chain);
    for i in 0..files {
        let tree = if i % 2 == 0 { &mut old } else { &mut new };
        tree.file(format!("{chain}/f{i:06}"), 4096);
    }
    (old, new)
}

/// P5-SEC-19: `diff`, over 1,000 changes of one size at the bottom of a
/// chain of 100 directories, `removed` and `added` in turn, orders the
/// changes whose sizes tie by one name of each, below the directory they
/// share: `--limit 5` reads as many names and entries over the 1,000 as
/// over 10 of them, but for the walk's and a few for each change more;
/// and the whole list spells the chain's 100 names once for the order,
/// not once for each change (101 names for each of the 1,000).
#[test]
fn p5_sec_19_diff_orders_tied_changes_by_a_name_each() {
    let (levels, _, files) = BROOM;
    let read = |n: usize, limit: Option<usize>| {
        let (old, new) = tied_changes(n);
        let (old_arena, old_rollup) = scan(&old);
        let (new_arena, new_rollup) = scan(&new);
        let old = ArenaView::new(&old_arena, &old_rollup, PathBuf::from(CHAIN_ROOT));
        let new = ArenaView::new(&new_arena, &new_rollup, PathBuf::from(CHAIN_ROOT));
        let (old, new) = (NamesRead::new(&old), NamesRead::new(&new));
        let q = DiffQuery {
            min_delta: 0,
            limit,
            ..query()
        };
        let (page, totals) = diff(&old, &new, &q);
        assert_eq!(totals.added_count + totals.removed_count, n as u64);
        let listed = limit.unwrap_or(n).min(n);
        assert_eq!(page.entries.len(), listed);
        // In path order, `removed` and `added` in turn.
        for (i, row) in page.entries.iter().enumerate() {
            assert_eq!(row.name, format!("f{i:06}"));
            assert_eq!(row.change, if i % 2 == 0 { "removed" } else { "added" });
        }
        (old.take() + new.take(), old.take_nodes() + new.take_nodes())
    };
    let (few, many) = (read(10, Some(5)), read(files, Some(5)));
    eprintln!("--limit 5: 10 changes {few:?}, 1,000 changes {many:?}");
    // The walk reads each file's name once and its entry a few times; to
    // place a change beside the others costs a name and a few entries
    // more. A path for each is 101 names and 101 entries.
    assert!(
        many.0 <= few.0 + 3 * (files - 10),
        "{} names over {files} changes, {} over 10",
        many.0,
        few.0
    );
    assert!(
        many.1 <= few.1 + 6 * (files - 10),
        "{} entries over {files} changes, {} over 10",
        many.1,
        few.1
    );
    let all = read(files, None);
    eprintln!("--all, 1,000 changes {all:?}");
    // The walk's names (the chain's 100 in each scan and the 1,000 files),
    // each row's own name, and each path's: the chain's 100 names once and
    // a name for each row, and a few to spare for each.
    let bound = 2 * levels + files + 2 * (levels + 1) + 4 * files;
    assert!(
        all.0 <= bound,
        "--all read {} names, more than {bound}",
        all.0
    );
}

/// The levels of [`zigzag_added`]'s chain.
const ZIGZAG: usize = 400;

/// Two scans of a chain of [`ZIGZAG`] directories of one-byte names below
/// [`CHAIN_ROOT`]: the old one bare, the new one with a file `g` added in
/// each of them, whose size ranks the directories by depth in zigzag order,
/// the deepest first, then the shallowest, then the second deepest, …; and
/// the depths of the files, in that order.
fn zigzag_added() -> (MemProvider, MemProvider, Vec<usize>) {
    let levels = ZIGZAG;
    let chain = vec!["d"; levels].join("/");
    let mut old = MemProvider::new(CHAIN_ROOT);
    let mut new = MemProvider::new(CHAIN_ROOT);
    old.dir(&chain);
    new.dir(&chain);
    let depths: Vec<usize> = (0..levels)
        .map(|rank| {
            if rank % 2 == 0 {
                levels - rank / 2
            } else {
                1 + rank / 2
            }
        })
        .collect();
    for (rank, &depth) in depths.iter().enumerate() {
        let dir = vec!["d"; depth].join("/");
        new.file(format!("{dir}/g"), (levels - rank) as u64 * 4096);
    }
    (old, new, depths)
}

/// P5-SEC-19: `diff` of a chain of 400 directories against the same chain
/// with a file added in each, whose sizes rank them in zigzag order (the
/// deepest, the shallowest, the second deepest, …), both ways (`added` and
/// `removed`), with no limit and `--limit 100`, spells the paths it lists
/// in the order of the scans, not of the ranking: beyond what it reads
/// with nothing to list, at most a name and an entry for each directory on
/// the paths listed and three of each for each row. With no limit it
/// builds them in the order the walk found the changes; each path spelled
/// from the one listed before it in the ranking's order would climb about
/// half the chain: 80,000 names and entries.
#[test]
fn p5_sec_19_diff_spells_the_paths_it_lists_in_the_scans_order() {
    let (bare, added, depths) = zigzag_added();
    let (bare_arena, bare_rollup) = scan(&bare);
    let (added_arena, added_rollup) = scan(&added);
    let bare = ArenaView::new(&bare_arena, &bare_rollup, PathBuf::from(CHAIN_ROOT));
    let added = ArenaView::new(&added_arena, &added_rollup, PathBuf::from(CHAIN_ROOT));
    let (bare, added) = (NamesRead::new(&bare), NamesRead::new(&added));
    for (forward, change) in [(true, "added"), (false, "removed")] {
        let (old, new) = if forward {
            (&bare, &added)
        } else {
            (&added, &bare)
        };
        let reads = || bare.take_reads() + added.take_reads();
        for limit in [None, Some(100)] {
            let q = |limit| DiffQuery {
                min_delta: 0,
                limit,
                ..query()
            };
            diff(old, new, &q(Some(0)));
            let nothing = reads();
            let (page, totals) = diff(old, new, &q(limit));
            let read = reads() - nothing;
            let listed = limit.unwrap_or(ZIGZAG);
            let depths = &depths[..listed];
            // The directories on the paths listed: the chain down to the
            // deepest file listed.
            let dirs = depths.iter().max().copied().unwrap_or(0);
            eprintln!(
                "{change} limit={limit:?}: {read} reads beyond {nothing}, {dirs} directories"
            );
            assert_eq!(totals.added_count + totals.removed_count, ZIGZAG as u64);
            let rows: Vec<(&str, String)> = page
                .entries
                .iter()
                .map(|e| (e.change, e.path.clone()))
                .collect();
            let expected: Vec<(&str, String)> = depths
                .iter()
                .map(|&d| (change, format!("{CHAIN_ROOT}{}/g", "/d".repeat(d))))
                .collect();
            assert_eq!(rows, expected, "{change} limit={limit:?}");
            // A row reads its own name and entry to be built, and again to
            // spell its path, with one of each to spare.
            let bound = 2 * dirs + 6 * listed;
            assert!(
                read <= bound,
                "{change} limit={limit:?}: {read} reads, more than {bound}"
            );
        }
    }
}

/// P5-SEC-19: `diff` of 200 files, each in a directory of its own side by
/// side at the bottom of a chain of 300 directories, against the same
/// files each grown by 4 KiB, whose paths are in the reverse order of
/// their directories' names, which the walk follows, `--limit 5` and
/// `--limit 100`, orders the changes that tie without copying the
/// directories above each: each change found ranks before those kept and
/// takes the worst one's place, and the changes kept hold the directories
/// above them, shared, so ordering them writes each directory once and a
/// few ids for each change, where a copy of the chain for each took 301
/// ids for each.
#[test]
fn p5_sec_19_diff_ties_hold_the_directories_above_them_without_a_copy_each() {
    let (levels, _, rows) = SIDED;
    let bound = sided_bound(rows);
    let old = sided_tree(levels, rows, true, &[("f", 4096)]);
    let new = sided_tree(levels, rows, true, &[("f", 8192)]);
    let (old_arena, old_rollup) = scan(&old);
    let (new_arena, new_rollup) = scan(&new);
    let old = ArenaView::new(&old_arena, &old_rollup, PathBuf::from(CHAIN_ROOT));
    let new = ArenaView::new(&new_arena, &new_rollup, PathBuf::from(CHAIN_ROOT));
    for limit in [5, 100] {
        crate::query::ties::ids_written();
        let (page, _) = diff(
            &old,
            &new,
            &DiffQuery {
                min_delta: 0,
                limit: Some(limit),
                ..query()
            },
        );
        let wrote = crate::query::ties::ids_written();
        eprintln!("--limit {limit}: diff wrote {wrote} ids");
        assert_eq!(page.entries.len(), limit);
        assert_eq!(
            page.entries[0].path,
            sided_path(levels, rows - 1, true, "f")
        );
        assert_eq!(
            page.entries[1].path,
            sided_path(levels, rows - 2, true, "f")
        );
        assert!(
            wrote <= bound,
            "--limit {limit}: wrote {wrote} ids, more than {bound}"
        );
    }
}

/// P5-SEC-19: `diff` of two scans of different roots, each with a file in
/// each of 100 directories side by side at the bottom of a chain of 300
/// directories, the old scan's removed and the new scan's added, all of
/// one size, `--limit 5` and `--limit 100`, lists what its whole list
/// lists first and orders the changes without climbing a chain again for
/// each directory. Its walk finds them directory by directory, a
/// directory's removed file and then its added one, each below the chain
/// of its own scan; ordering takes the changes of one scan together and
/// then the other's, by their places, so it climbs each scan's chain once,
/// where taking them in the order found would climb a whole chain at each
/// directory: about 60,000 ids.
#[test]
fn p5_sec_19_diff_of_two_roots_takes_each_scans_ties_together() {
    const LEVELS: usize = 300;
    const DIRS: usize = 100;
    const ROWS: usize = 2 * DIRS;
    let chain = vec!["d"; LEVELS].join("/");
    let mut old = MemProvider::new("/o");
    let mut new = MemProvider::new("/n");
    for dir in 0..DIRS {
        old.file(format!("{chain}/e{dir:03}/a"), 4096);
        new.file(format!("{chain}/e{dir:03}/b"), 4096);
    }
    let (old_arena, old_rollup) = scan(&old);
    let (new_arena, new_rollup) = scan(&new);
    let old = ArenaView::new(&old_arena, &old_rollup, PathBuf::from("/o"));
    let new = ArenaView::new(&new_arena, &new_rollup, PathBuf::from("/n"));
    let q = DiffQuery {
        min_delta: 0,
        ..query()
    };
    let (whole, _) = diff(&old, &new, &q);
    assert_eq!(whole.entries.len(), ROWS);
    // Each scan's chain once, and a few ids for each change.
    let bound = (2 * 2 * (LEVELS + 3) + 34 * ROWS) as u64;
    for limit in [5, 100] {
        crate::query::ties::ids_written();
        let (page, _) = diff(
            &old,
            &new,
            &DiffQuery {
                limit: Some(limit),
                ..q
            },
        );
        let wrote = crate::query::ties::ids_written();
        eprintln!("--limit {limit}: diff wrote {wrote} ids");
        assert_eq!(page.total_count, ROWS as u64);
        assert_eq!(rows(&page), rows(&whole)[..limit]);
        assert!(
            wrote <= bound,
            "--limit {limit}: wrote {wrote} ids, more than {bound}"
        );
    }
}

/// The stream of a walk of the tree `entries` names below [`CHAIN_ROOT`]:
/// each a path and its kind and bytes, every directory before what it
/// holds.
fn stream(entries: &[(&str, duscope_walk::Kind, u64)]) -> Vec<duscope_walk::ScanEvent> {
    let mut dirs: std::collections::HashMap<&str, u32> = [("", 0)].into();
    let mut events = vec![chain_entry(b"t", 0, Some(0), 0)];
    for &(path, kind, bytes) in entries {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        let dir = (kind == duscope_walk::Kind::Dir).then(|| {
            let id = u32::try_from(dirs.len()).unwrap();
            dirs.insert(path, id);
            id
        });
        let mut event = chain_entry(name.as_bytes(), dirs[parent], dir, bytes);
        if let duscope_walk::ScanEvent::Entry(entry) = &mut event {
            entry.kind = kind;
        }
        events.push(event);
    }
    events
}

/// The tree [`p5_core_33_saved_scans_diff_as_their_trees_in_memory_do`]
/// compares from: every change a walk meets (a file grown, shrunk, added
/// or removed, a directory added or removed whole, a file become a
/// directory and the reverse, another kind of file) beside entries that
/// did not change, files before subdirectories in each directory.
fn changed_trees() -> (Vec<duscope_walk::ScanEvent>, Vec<duscope_walk::ScanEvent>) {
    use duscope_walk::Kind::{Dir, File, Symlink};
    let old = [
        ("a.txt", File, 3 * MIB),
        ("gone.txt", File, 2 * MIB),
        ("grow.bin", File, MIB),
        ("k1", File, MIB),
        ("link", File, 10),
        ("shrink.bin", File, 5 * MIB),
        ("small.bin", File, 1_000),
        ("k2", Dir, 0),
        ("k2/x.bin", File, 4 * MIB),
        ("olddir", Dir, 0),
        ("olddir/1.bin", File, MIB),
        ("olddir/2.bin", File, MIB),
        ("sub", Dir, 0),
        ("sub/same.bin", File, 2 * MIB),
        ("sub/deep", Dir, 0),
        ("sub/deep/f.bin", File, MIB),
        ("sub/deep/g.bin", File, 3 * MIB),
    ];
    let new = [
        ("a.txt", File, 3 * MIB),
        ("grow.bin", File, 3 * MIB),
        ("k2", File, MIB),
        ("link", Symlink, 10),
        ("shrink.bin", File, 2 * MIB),
        ("small.bin", File, 2_000),
        ("tiny.txt", File, 100),
        ("k1", Dir, 0),
        ("k1/in.bin", File, 2 * MIB),
        ("newdir", Dir, 0),
        ("newdir/n.bin", File, 7 * MIB),
        ("newdir/m", Dir, 0),
        ("newdir/m/o.bin", File, MIB),
        ("sub", Dir, 0),
        ("sub/same.bin", File, 2 * MIB),
        ("sub/deep", Dir, 0),
        ("sub/deep/f.bin", File, 6 * MIB),
        ("sub/deep/g.bin", File, 3 * MIB),
    ];
    (stream(&old), stream(&new))
}

/// A tree in memory of `events`, as [`crate::query::tests::written`] saves it.
fn in_memory(events: Vec<duscope_walk::ScanEvent>) -> (Arena, RollUp) {
    let mut arena = Arena::new(Attrs::Basic);
    for event in events {
        arena.push(event).unwrap();
    }
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

/// P5-CORE-33: `diff` of two saved scans, as the verb reads them (each a
/// [`Subtree`] of its index at the root), lists what it lists of the same
/// two trees in memory, row for row and in the same order, whatever the
/// query: with and without `--min-delta`, a limit, `--depth` and either
/// size. Its rows are pinned too.
#[test]
fn p5_core_33_saved_scans_diff_as_their_trees_in_memory_do() {
    let env = TestEnv::new();
    let scans = env.tmp_dir().join("scans");
    let (old_events, new_events) = changed_trees();
    written(&scans.join("old"), old_events.clone());
    written(&scans.join("new"), new_events.clone());
    let (old_index, new_index) = (opened(&scans, "old"), opened(&scans, "new"));
    let (old_saved, new_saved) = (Subtree::new(&old_index, 0), Subtree::new(&new_index, 0));
    let ((oa, or), (na, nr)) = (in_memory(old_events), in_memory(new_events));
    let old_memory = ArenaView::new(&oa, &or, PathBuf::from(CHAIN_ROOT));
    let new_memory = ArenaView::new(&na, &nr, PathBuf::from(CHAIN_ROOT));
    let queries = [
        query(),
        DiffQuery {
            min_delta: 0,
            ..query()
        },
        DiffQuery {
            limit: Some(3),
            ..query()
        },
        DiffQuery {
            depth: Some(1),
            min_delta: 0,
            ..query()
        },
        DiffQuery {
            size: SizeKind::Allocated,
            min_delta: 0,
            limit: Some(4),
            depth: None,
        },
    ];
    for q in &queries {
        let saved = diff(&old_saved, &new_saved, q);
        assert_eq!(saved, diff(&old_memory, &new_memory, q), "{q:?}");
        assert_eq!(old_index.failure(), None);
        assert_eq!(new_index.failure(), None);
    }
    let (page, totals) = diff(&old_saved, &new_saved, &queries[0]);
    let listed: Vec<(String, &str, Option<u64>)> = page
        .entries
        .iter()
        .map(|e| (rows_path(e), e.change, e.collapsed_count))
        .collect();
    let row = |path: &str, change, count| (path.to_owned(), change, count);
    assert_eq!(
        listed,
        [
            row("newdir", "added", Some(4)),
            row("sub/deep/f.bin", "grown", None),
            row("k2", "kind_changed", None),
            row("shrink.bin", "shrunk", None),
            row("gone.txt", "removed", None),
            row("grow.bin", "grown", None),
            row("olddir", "removed", Some(3)),
            row("k1", "kind_changed", None),
            row("tiny.txt", "added", None),
            row("link", "kind_changed", None),
        ]
    );
    assert_eq!(
        (
            totals.added_count,
            totals.removed_count,
            totals.changed_count
        ),
        (8, 7, 5)
    );
}

/// A row's path below [`CHAIN_ROOT`].
fn rows_path(entry: &DiffEntry) -> String {
    let below = entry.path.strip_prefix(CHAIN_ROOT).unwrap_or(&entry.path);
    below.trim_start_matches('/').to_owned()
}

/// A view that counts, for each entry, the reads of its node and of its
/// name, and gives the saved scan it reads ([`TreeView::as_index`]) as the
/// view it wraps does, so that a walk holds each entry to the layout
/// through it.
struct Counted<'a, V: crate::query::TreeView + ?Sized> {
    view: &'a V,
    nodes: std::cell::RefCell<Vec<u32>>,
    names: std::cell::RefCell<Vec<u32>>,
}

impl<'a, V: crate::query::TreeView + ?Sized> Counted<'a, V> {
    fn new(view: &'a V) -> Counted<'a, V> {
        let len = view.len() as usize;
        Counted {
            view,
            nodes: std::cell::RefCell::new(vec![0; len]),
            names: std::cell::RefCell::new(vec![0; len]),
        }
    }
}

impl<V: crate::query::TreeView + ?Sized> crate::query::TreeView for Counted<'_, V> {
    fn len(&self) -> u32 {
        self.view.len()
    }

    fn node(&self, id: u32) -> crate::query::Node {
        self.nodes.borrow_mut()[id as usize] += 1;
        self.view.node(id)
    }

    fn root_path(&self) -> &std::path::Path {
        self.view.root_path()
    }

    fn full_attrs(&self) -> bool {
        self.view.full_attrs()
    }

    fn name(&self, id: u32) -> std::borrow::Cow<'_, [u8]> {
        self.names.borrow_mut()[id as usize] += 1;
        self.view.name(id)
    }

    fn as_index(&self) -> Option<(&crate::index::Index, u32)> {
        self.view.as_index()
    }
}

/// P5-CORE-33: `diff` of two saved scans of an unchanged tree, as the
/// verb reads them, reads each entry's node once and each name below the
/// root once, in both scans: listing a directory's children reads what
/// comparing them and walking below them needs, and none is read again.
/// The root's node is read once more, for the totals' net bytes. Before
/// P5-CORE-33, a file's node was read twice (to hold it to the layout,
/// then to compare it) and a directory's four times.
#[test]
fn p5_core_33_diff_reads_each_entrys_node_and_name_once() {
    let env = TestEnv::new();
    let scans = env.tmp_dir().join("scans");
    let (events, _) = changed_trees();
    written(&scans.join("old"), events.clone());
    written(&scans.join("new"), events);
    let (old_index, new_index) = (opened(&scans, "old"), opened(&scans, "new"));
    let (old_saved, new_saved) = (Subtree::new(&old_index, 0), Subtree::new(&new_index, 0));
    let (old, new) = (Counted::new(&old_saved), Counted::new(&new_saved));
    let (page, totals) = diff(&old, &new, &query());
    assert_eq!(page.total_count, 0);
    assert_eq!(totals, DiffTotals::default());
    for view in [&old, &new] {
        let nodes = view.nodes.borrow();
        let names = view.names.borrow();
        assert_eq!(nodes.len(), 18);
        assert_eq!(nodes[0], 2, "the root's node");
        assert!(
            nodes[1..].iter().all(|&n| n == 1),
            "node reads by id: {nodes:?}"
        );
        assert_eq!(names[0], 0, "the root's name");
        assert!(
            names[1..].iter().all(|&n| n == 1),
            "name reads by id: {names:?}"
        );
    }
}

/// P5-CORE-33: a saved scan whose rows break the layout a walk holds them
/// to fails `diff` with the first row it reads that does not hold, worded
/// as before: a file that names another directory its parent, a
/// directory that does, and a directory whose subtree ends past the
/// root's; in the old scan or the new.
#[test]
fn p5_core_33_a_row_out_of_the_layout_fails_the_diff_as_before() {
    let env = TestEnv::new();
    let (events, _) = changed_trees();
    // Ids, as the writer lays the tree out: 0 the root, 1-7 its files
    // (a.txt, gone.txt, grow.bin, k1, link, shrink.bin, small.bin), 8 k2,
    // 9 k2/x.bin, 10 olddir, 11-12 its files, 13 sub, 14 sub/same.bin,
    // 15 sub/deep, 16-17 its files.
    let damages = [
        (
            "UPDATE files SET parent_id = 8 WHERE id = 14",
            "dirs row 13: its files_end takes in id 14 as a file, which is not a file whose \
             parent_id is 13",
        ),
        (
            "UPDATE dirs SET parent_id = 10 WHERE id = 15",
            "dirs row 13: its last_id takes in id 15 as a directory, which is not a directory \
             whose parent_id is 13",
        ),
        (
            "UPDATE dirs SET last_id = 16 WHERE id = 0",
            "dirs row 13: its parent_id 0 and last_id 17 put it outside the subtree of the entry \
             0, which ends at 16",
        ),
    ];
    for (at, (damage, reported)) in damages.iter().enumerate() {
        for damaged in ["old", "new"] {
            let scans = env.tmp_dir().join(format!("scans-{at}-{damaged}"));
            written(&scans.join("old"), events.clone());
            written(&scans.join("new"), events.clone());
            let file = crate::index::index_path(
                &scans.join(damaged),
                &crate::index::ScanId::new(b"chain", 1, [0; 8]),
            );
            rusqlite::Connection::open(&file)
                .unwrap()
                .execute(damage, [])
                .unwrap();
            let (old_index, new_index) = (opened(&scans, "old"), opened(&scans, "new"));
            let old = Subtree::new(&old_index, 0);
            let new = Subtree::new(&new_index, 0);
            diff(&old, &new, &query());
            let (failed, held) = if damaged == "old" {
                (&old_index, &new_index)
            } else {
                (&new_index, &old_index)
            };
            assert_eq!(
                failed.failure().as_deref(),
                Some(*reported),
                "{damage}, {damaged}"
            );
            assert_eq!(held.failure(), None, "{damage}, {damaged}");
        }
    }
}
