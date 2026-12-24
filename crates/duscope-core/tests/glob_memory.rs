//! P5-SEC-08: matching a tool call's globs holds a bounded amount of memory,
//! whatever the globs and the names they are matched against. A glob whose
//! lazy DFA grows a new state for each byte it reads, matched against long
//! names, once filled 10 MiB and more for each glob compiled on its own: a
//! classes table's directory rules, a caches table's names, and a tool's
//! `exclude` or `glob` argument ending in a literal extension. And a set of
//! many globs matched without its lazy DFA once kept two capture slots for
//! each glob in each automaton state, so that it grew as their square.
//!
//! In a tool call and from a shell alike. One test in its own binary, so
//! that the process's resident size moves with nothing else.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fmt::Write as _;
use std::process::Command;

use duscope_core::query::globs;
use duscope_core::rules::{Caches, Classes};

/// The globs of each source.
const GLOBS: usize = 8;
/// The globs of a long argument: about 16 KB of them, whose automaton is
/// too large for a tool call's lazy DFA, so that they are matched without.
const MANY: usize = 300;
/// The most a source's matching may add to the process, in KiB: an eighth
/// of what one of those globs held on its own before.
const LIMIT_KIB: u64 = 12 << 10;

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

/// `*a`, sixteen `?` and a class of many code points: each byte read can
/// make a new DFA state, and each state's transitions are wide.
fn costly() -> String {
    let mut class = String::new();
    let points = (0x22..=0x7e_u32)
        .step_by(2)
        .filter(|&c| c != 0x5c && c != 0x5e)
        .chain((0xa0..=0xfe).step_by(2))
        .chain((0x100..=0x780).step_by(0x80))
        .chain((0x2000..=0xe000).step_by(0x2000))
        .chain([0x1_0000, 0x4_0000, 0x10_0000]);
    for c in points {
        class.push(char::from_u32(c).unwrap());
    }
    format!("*a{}[{class}]*", "?".repeat(16))
}

/// 128 names of 250 bytes of `a` and `b`, the same on every run.
fn names() -> Vec<Vec<u8>> {
    let mut state: u64 = 7;
    (0..128)
        .map(|_| {
            (0..250)
                .map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    if state >> 63 == 0 { b'a' } else { b'b' }
                })
                .collect()
        })
        .collect()
}

fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// What matching `GLOBS` costly globs of each source grew the process by,
/// in KiB: a classes table's directory rules, a caches table's names and a
/// tool's `exclude` argument; and `MANY` globs of a long argument. In a tool
/// call when `call` holds, from a shell otherwise.
fn grown(call: bool) -> [(&'static str, u64); 4] {
    let run = || {
        let names = names();
        let glob = costly();

        // A classes table's directory rules, each `kN/<glob>`.
        let mut table = String::from("[dir]\n");
        for i in 0..GLOBS {
            writeln!(
                table,
                "{} = \"media\"",
                toml_string(&format!("k{i}/{glob}"))
            )
            .unwrap();
        }
        let classes = Classes::parse(&table, "user.toml").unwrap();
        // Under `kz`, which no rule names, each name is tried against every
        // rule whose last component it matches: all of them.
        let before = rss_kib();
        let matched = names
            .iter()
            .filter(|name| {
                classes
                    .of_dir(&[b"kz".as_slice(), name.as_slice()])
                    .is_some()
            })
            .count();
        let classes_kib = rss_kib().saturating_sub(before);
        assert_eq!(matched, 0);
        let matched = names
            .iter()
            .filter(|name| {
                classes
                    .of_dir(&[b"k0".as_slice(), name.as_slice()])
                    .is_some()
            })
            .count();
        assert!(matched > 0, "no name matched the classes rule");

        // A caches table's rules, each named `<glob>`.
        let mut table = String::new();
        for _ in 0..GLOBS {
            writeln!(
                table,
                "[[rule]]\nname = {}\nmarkers = [\"m\"]\nregenerable_by = \"unknown\"",
                toml_string(&glob)
            )
            .unwrap();
        }
        let caches = Caches::parse(&table, "user.toml").unwrap();
        let before = rss_kib();
        let matched: usize = names
            .iter()
            .map(|name| {
                caches
                    .rules()
                    .iter()
                    .filter(|rule| rule.name_matches(name))
                    .count()
            })
            .sum();
        let caches_kib = rss_kib().saturating_sub(before);
        assert!(matched > 0, "no name matched a cache rule");

        // A tool's `exclude` argument: globs ending in `.rs`, which globset
        // compiled one by one.
        let patterns: Vec<String> = (0..GLOBS).map(|i| format!("{glob}{i}.rs")).collect();
        let set = globs(patterns.iter().map(String::as_str)).unwrap();
        let before = rss_kib();
        let matched = names
            .iter()
            .filter(|name| {
                set.is_match(format!("d/{}0.rs", String::from_utf8_lossy(name)).as_str())
            })
            .count();
        let args_kib = rss_kib().saturating_sub(before);
        assert!(matched > 0, "no name matched an argument");

        // A long argument: many globs of `*a` repeated, each numbered.
        let patterns: Vec<String> = (0..MANY)
            .map(|i| format!("{}{i}.rs", "*a".repeat(24)))
            .collect();
        let many = globs(patterns.iter().map(String::as_str)).unwrap();
        let before = rss_kib();
        // A few names: without a lazy DFA each takes a while.
        let matched = names[..8]
            .iter()
            .filter(|name| {
                many.is_match(format!("d/{}0.rs", String::from_utf8_lossy(name)).as_str())
            })
            .count();
        let many_kib = rss_kib().saturating_sub(before);
        assert!(matched > 0, "no name matched the long argument");
        drop((classes, caches, set, many));
        [
            ("classes", classes_kib),
            ("caches", caches_kib),
            ("arguments", args_kib),
            ("a long argument", many_kib),
        ]
    };
    if call {
        duscope_core::live::checked(run)
    } else {
        run()
    }
}

#[test]
fn p5_sec_08_matching_costly_globs_holds_a_bounded_cache() {
    for call in [true, false] {
        let grown = grown(call);
        assert!(
            grown.iter().all(|&(_, kib)| kib < LIMIT_KIB),
            "matching {GLOBS} globs of each source grew the process by (KiB) {grown:?}, \
             in a tool call: {call}"
        );
    }
}
