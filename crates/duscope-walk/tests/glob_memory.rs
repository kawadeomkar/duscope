//! P5-SEC-08: a walk's excludes hold a bounded cache for each worker,
//! whatever the globs and the names they are matched against. A client that
//! can write duscope's configuration chooses the `[excludes]` an MCP tool
//! call's scan matches against every path, and each worker keeps the lazy
//! DFA of its own: a glob whose DFA grows a new state for each byte it
//! reads, matched against long names, once filled 10 MiB and more for each
//! glob and each worker.
//!
//! One test in its own binary, so that the process's resident size moves
//! with nothing else.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::process::Command;

use duscope_walk::glob::{Limits, Set};
use duscope_walk::{MemProvider, ScanEvent, Skip, WalkOptions, walk_with};
use globset::{Glob, GlobBuilder};

/// The globs of the excludes.
const GLOBS: usize = 8;
/// The workers of the walk.
const WORKERS: usize = 4;
/// The most each worker's matching may add to the process, in KiB: an
/// eighth of what one of those globs held on its own before, for each.
const PER_WORKER_KIB: u64 = 3 << 10;

/// This process's resident size, in KiB.
fn rss_kib() -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// `*a`, sixteen `?` and a class of many code points, then `*` and `i`:
/// each byte read can make a new DFA state, and each state's transitions
/// are wide.
fn costly(i: usize) -> String {
    let mut class = String::new();
    let points = (0x22..=0x7e_u32)
        .step_by(2)
        .filter(|&c| !matches!(c, 0x2c | 0x2f | 0x5c | 0x5e))
        .chain((0xa0..=0xfe).step_by(2))
        .chain((0x100..=0x780).step_by(0x80))
        .chain((0x2000..=0xe000).step_by(0x2000))
        .chain([0x1_0000, 0x4_0000, 0x10_0000]);
    for c in points {
        class.push(char::from_u32(c).unwrap());
    }
    format!("*a{}[{class}]*{i}", "?".repeat(16))
}

/// `n` names of 250 bytes of `a` and `b`, the same on every run.
fn names(n: usize) -> Vec<String> {
    let mut state: u64 = 7;
    (0..n)
        .map(|_| {
            (0..250)
                .map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    if state >> 63 == 0 { 'a' } else { 'b' }
                })
                .collect()
        })
        .collect()
}

#[test]
fn p5_sec_08_a_walks_costly_excludes_hold_a_bounded_cache_for_each_worker() {
    // A made-up tree: 64 directories of 32 files, every name made up.
    let names = names(64 * 32 + 64);
    let mut tree = MemProvider::new("/t");
    let (dirs, files) = names.split_at(64);
    for (d, dir) in dirs.iter().enumerate() {
        for file in &files[d * 32..(d + 1) * 32] {
            tree.file(format!("{dir}/{file}"), 1);
        }
    }
    // The client's `[excludes]` as a tool call's scan compiles them: each
    // matches at every depth, `*` within a component. The last one leaves
    // out one directory, so the walk is seen to match.
    let mut patterns: Vec<String> = (0..GLOBS - 1).map(costly).collect();
    patterns.push(dirs[0].clone());
    let globs: Vec<Glob> = patterns
        .iter()
        .map(|p| {
            GlobBuilder::new(&format!("**/{p}"))
                .literal_separator(true)
                .build()
                .unwrap()
        })
        .collect();
    let opts = WalkOptions {
        threads: WORKERS,
        excludes: Set::new(&globs, Limits::Call).unwrap(),
        ..WalkOptions::default()
    };
    let before = rss_kib();
    let mut entries = 0_usize;
    let mut excluded = 0_usize;
    for _ in 0..4 {
        walk_with(&tree, tree.root_path(), &opts, &mut |event| match event {
            ScanEvent::Entry(_) => entries += 1,
            ScanEvent::Skipped {
                reason: Skip::Excluded,
                ..
            } => excluded += 1,
            _ => {}
        })
        .unwrap();
    }
    let grown = rss_kib().saturating_sub(before);
    assert_eq!(excluded, 4, "the walk left out no directory");
    assert!(
        entries > 4 * 63 * 32,
        "the walk delivered {entries} entries"
    );
    let limit = WORKERS as u64 * PER_WORKER_KIB;
    assert!(
        grown < limit,
        "{WORKERS} workers matching {GLOBS} costly excludes grew the process by {grown} KiB, \
         past {limit} KiB"
    );
}
