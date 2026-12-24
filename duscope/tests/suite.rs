//! P1-TEST-01: the phase-1 suite's own checks. The scan's `--json` goldens,
//! basic and `--attrs full`, and the `--plain` and table goldens of scan,
//! tree, by-type and stale (the other `--json` goldens and top's four
//! formats live beside their packages' tests); `du` parity of the binary's
//! totals on the fixture tree, and on a system tree in the nightly; and the
//! scan's peak RSS per entry on the benchmark trees. P2-QRY-13 and
//! P2-QRY-14: the peak RSS of `--all`, which streams its rows, on T2.
//! P5-CORE-17: Ctrl-C stops an import whose roll-up walked from each hard
//! link to the root, within two seconds.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use duscope_testkit::{TestEnv, golden, replace_values};

fn duscope(env: &TestEnv) -> Command {
    Command::from_std(env.cmd())
}

/// The binary the nightly checks: `DUSCOPE_BENCH_BIN` (its release build,
/// musl on Linux, as the packages ship it), else the one this test run
/// built.
fn shipped(env: &TestEnv) -> OsString {
    std::env::var_os("DUSCOPE_BENCH_BIN").unwrap_or_else(|| env.cmd().get_program().to_owned())
}

/// Whether the platform tests were asked for: the nightly sets
/// `DUSCOPE_TEST_PLATFORM=1`; a bare `--ignored` run skips them.
fn platform_tests() -> bool {
    let on = std::env::var_os("DUSCOPE_TEST_PLATFORM").is_some_and(|v| v == "1");
    if !on {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
    }
    on
}

/// The shared normalisation, and the thread count, which follows the
/// machine's cores.
fn normalize(text: &str, root: &Path) -> String {
    let mut text = duscope_testkit::normalize(text, root);
    replace_values(&mut text, "\"thread_count\":", ',', "0");
    text
}

/// The `--json` scan of `root` by the [`shipped`] binary.
fn scan_json(env: &TestEnv, args: &[&str], root: &Path) -> serde_json::Value {
    let out = Command::from_std(env.command(shipped(env)))
        .arg("scan")
        .args(args)
        .arg("--json")
        .arg(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The first number `du` prints for `root` with `flags`, in KiB.
fn du(env: &TestEnv, flags: &[&str], root: &Path) -> u64 {
    let out = env.command("du").args(flags).arg(root).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    text.split_whitespace()
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| {
            panic!(
                "du {flags:?}: {text}{}",
                String::from_utf8_lossy(&out.stderr)
            )
        })
}

/// Asserts that a scan of `root` allocates what `du -skx` counts. Clones
/// are left undeduplicated, as `du` counts them. Apparent sizes are held
/// to `du` by P1-WALK-02's and P1-WALK-03's provider tests, which know
/// where the `du`s differ (coreutils 9.4 left a directory's own size out
/// of `--apparent-size`; Apple's `-A` rounds each entry to 512 bytes).
///
/// `-x` keeps a scan on the root's mount, and `du -x` on the root's
/// device: they count alike only in a tree with no mount and no subvolume
/// below its root. A mount point counts its own blocks in duscope (and in
/// BSD `du`) and not in GNU `du`, a bind mount of the root's own
/// filesystem is entered by GNU `du -x` and not by `-x`, and a btrfs
/// subvolume inside the root's mount the other way round. So the scan is
/// saved, and its tables are asked first whether the tree holds any.
fn assert_du_parity(env: &TestEnv, root: &Path) {
    let scan = &scan_json(
        env,
        &["-x", "--no-clones", "--treemap", "never", "--save"],
        root,
    )["scan"];
    let below = mounts_below_the_root(env, root, scan["id"].as_str().unwrap());
    assert_eq!(
        below,
        0,
        "{} holds {below} volumes, mount points or subvolumes below its root, which \
         -x (the root's mount) and du -x (the root's device) count differently",
        root.display()
    );
    assert_eq!(
        scan["error_count"],
        0,
        "{} has entries this user cannot read; du and duscope count those differently",
        root.display()
    );
    // On overlayfs an inode number is not stable across layers, so duscope
    // counts every link of a file and du only the first (a container's /usr).
    assert_ne!(
        scan["fs_type"],
        "overlay",
        "{} is on overlayfs, where duscope does not deduplicate hard links",
        root.display()
    );
    let kib = scan["total_allocated_bytes"]
        .as_u64()
        .unwrap()
        .div_ceil(1024);
    assert_eq!(kib, du(env, &["-skx"], root), "du -skx {}", root.display());
}

/// The volumes other than the root's, the mount points and the subvolumes
/// below the root of the saved scan `id`: the `scan_volumes` rows past the
/// root's own, and the rows below the root flagged `mount_root` (bit 6; a
/// file mounted on its own carries it too) or `subvolume` (bit 7).
fn mounts_below_the_root(env: &TestEnv, root: &Path, id: &str) -> u64 {
    let sql = "SELECT (SELECT count(*) FROM scan_volumes) - 1 \
               + (SELECT count(*) FROM dirs WHERE id > 0 AND flags & 192 != 0) \
               + (SELECT count(*) FROM files WHERE flags & 64 != 0)";
    let out = Command::from_std(env.command(shipped(env)))
        .args(["query", "--no-scan", "--scan", id, "--json", "--sql", sql])
        .arg(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    answer["result"]["rows"][0][0]
        .as_u64()
        .unwrap_or_else(|| panic!("{answer}"))
}

#[test]
fn p1_test_01_scan_json_golden_on_the_fixture_tree() {
    let env = TestEnv::new();
    let home = env.fixtures().path("home");
    let out = duscope(&env)
        .args(["scan", "--json", "--threads", "4"])
        .arg(&home)
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    golden(
        &format!("scan_json_home@{}.snap", std::env::consts::OS),
        &normalize(&text, &home),
    );
}

/// The scan's `--json` with `--attrs full`: the same rows and totals as a
/// basic scan, under `attrs: full`. The phase-1 rows have no field for
/// mode, owner, group or birth time; P1-WALK-05's tests hold those to
/// `lstat`.
#[test]
fn p1_test_01_scan_json_attrs_full_golden_on_the_fixture_tree() {
    let env = TestEnv::new();
    let home = env.fixtures().path("home");
    let out = duscope(&env)
        .args(["scan", "--json", "--attrs", "full", "--threads", "4"])
        .arg(&home)
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    golden(
        &format!("scan_json_attrs_full@{}.snap", std::env::consts::OS),
        &normalize(&text, &home),
    );
}

/// `--plain` and table goldens of scan, tree, by-type and stale on the
/// fixture tree, with the arguments of their `--json` goldens (P1-CLI-03's
/// `verbs.rs`; top's four formats are P1-CLI-02's `output.rs`).
#[test]
fn p1_test_01_plain_and_table_goldens_for_scan_tree_by_type_and_stale() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().path("home")).unwrap();
    let home = root.to_str().unwrap();
    let os = std::env::consts::OS;
    let verbs: [(&str, &[&str]); 4] = [
        ("scan", &["scan", home]),
        (
            "tree",
            &[
                "tree",
                home,
                "--depth",
                "2",
                "--min-pct",
                "5",
                "--limit",
                "20",
            ],
        ),
        ("by_type", &["by-type", home, "--examples", "2"]),
        (
            "stale",
            &[
                "stale",
                home,
                "--older-than",
                "1y",
                "--min-size",
                "1M",
                "--limit",
                "10",
            ],
        ),
    ];
    let formats: [(&str, &[&str]); 2] = [
        ("plain", &["--plain", "--header"]),
        ("table", &["--format", "table"]),
    ];
    for (verb, args) in verbs {
        for (format, flags) in formats {
            let out = duscope(&env)
                .args(args)
                .args(["--threads", "4"])
                .args(flags)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{verb} {format}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let text = normalize(&String::from_utf8(out.stdout).unwrap(), &root);
            // stale's plain records are the same on both platforms (each
            // file it lists allocates exactly its length), so one copy.
            if (verb, format) == ("stale", "plain") {
                golden("stale_plain_home.snap", &without_ctime(&text));
            } else {
                golden(&format!("{verb}_{format}_home@{os}.snap"), &text);
            }
        }
    }
}

/// `stale --plain --header` with each record's ctime, the fourth field, as
/// `<built>`: a fixture's ctime is when the tree was built.
fn without_ctime(text: &str) -> String {
    let mut lines = text.lines();
    let header = lines.next().unwrap_or_default();
    assert_eq!(header.split('\t').nth(3), Some("ctime"), "{header}");
    let mut out = format!("{header}\n");
    for line in lines {
        let mut fields: Vec<&str> = line.split('\t').collect();
        fields[3] = "<built>";
        out.push_str(&fields.join("\t"));
        out.push('\n');
    }
    out
}

#[test]
fn p1_test_01_scan_totals_equal_du_on_the_fixture_tree() {
    let env = TestEnv::new();
    assert_du_parity(&env, &env.fixtures().path("home"));
}

/// `du` parity on a system tree: `/usr` on Linux and `/Applications` on
/// macOS, or `DUSCOPE_PARITY_ROOT`, of the [`shipped`] binary. The nightly
/// runs it on the bench runners; a pull request never does.
#[test]
#[ignore = "reads a system tree; DUSCOPE_TEST_PLATFORM=1, run by nightly-bench.yml"]
fn p1_test_01_scan_totals_equal_du_on_a_system_tree() {
    if !platform_tests() {
        return;
    }
    let env = TestEnv::new();
    let root = std::env::var_os("DUSCOPE_PARITY_ROOT").map_or_else(
        || {
            PathBuf::from(if cfg!(target_os = "macos") {
                "/Applications"
            } else {
                "/usr"
            })
        },
        PathBuf::from,
    );
    assert_du_parity(&env, &root);
}

/// The scan's peak RSS per entry on each benchmark tree that is built,
/// counted above a small scan's (DEV-106): the median peak of five runs on
/// the tree, less the median peak of five runs on a tree of 1,000 directories
/// of 4 files that the test makes, over the entries between the two. The
/// small scan holds what any scan costs before its entries (the binary, the
/// worker threads and their allocator heaps), which grows with each verb the
/// binary gains and would otherwise weigh on T1's 500,001 entries twice as
/// hard as on T2's million. With basic attributes at most 100 bytes on T1 and
/// T2 and 130 on T3 (P1-CORE-01's budget), and with `--attrs full` at most 130
/// on T1 and T2 and 160 on T3 (P1-TEST-01's); the gate holds both (DEV-49).
/// The whole peak per entry is printed beside it. The peak moves by a few
/// bytes per entry from run to run with how the workers' batches overlap
/// (Linux T1 measured 128.2 to 132.6), so the highest run would fail some
/// nights with no change. The trees are `DUSCOPE_BENCH_TREES`, else
/// `bench/.trees`; hyperfine (`HYPERFINE`, else on the PATH) reads the peak,
/// as the harness does. The binary is the [`shipped`] one: run it on a
/// release build (`cargo test --release`).
///
/// The same measurement runs a second time with `--save`, the figure
/// acceptance target 5 names (P2-IDX-07), against budgets of its own: the
/// peak then includes `SQLite`'s page cache and the sort of the index keys
/// besides the arena, and the small scan is saved too, so the per-entry
/// figure is still counted above what any save costs. Each pass also holds
/// the small scan's own peak to a cap of its own. A budget or a cap of
/// [`None`] is one not yet set from a nightly's figures: that pass prints
/// its figures and ends with a `::warning` annotation naming each such limit
/// ([`pending_warning`]), and none of them fails a check. Each tree's saves
/// are removed before the next is measured, so that the runner holds seven
/// index files per tree per attribute level at the most.
#[test]
#[ignore = "needs the bench trees and hyperfine; DUSCOPE_TEST_PLATFORM=1, run by nightly-bench.yml"]
fn p1_test_01_peak_rss_per_entry_on_the_bench_trees() {
    if !platform_tests() {
        return;
    }
    let env = TestEnv::new();
    // Named trees must be there (the nightly); the default ones may not.
    let named = std::env::var_os("DUSCOPE_BENCH_TREES");
    let trees = named.clone().map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../bench/.trees"),
        PathBuf::from,
    );
    let hyperfine = std::env::var_os("HYPERFINE").unwrap_or_else(|| "hyperfine".into());
    let bin = shipped(&env);
    let small = env.tmp_dir().join("small");
    for dir in 0..1000 {
        let dir = small.join(format!("d{dir:03}"));
        fs::create_dir_all(&dir).unwrap();
        for file in 0..4 {
            fs::write(dir.join(format!("f{file}")), b"x").unwrap();
        }
    }
    let tenths = |bytes: u64, entries: u64| {
        let tenths = bytes * 10 / entries;
        format!("{}.{}", tenths / 10, tenths % 10)
    };
    let mut measured = 0;
    for gate in &RSS_GATES {
        let measure = |root: &Path, attrs: &str, name: &str| {
            rss_peaks(&env, &hyperfine, &bin, root, attrs, name, gate)
        };
        for (attrs, rows) in &gate.budgets {
            if !rows.iter().any(|(tree, _)| trees.join(tree).is_dir()) {
                for (tree, _) in rows {
                    eprintln!("skipped {tree}: not built under {}", trees.display());
                }
                continue;
            }
            let (base_entries, base_peaks) = measure(&small, attrs, "small");
            let base = base_peaks[2];
            eprintln!(
                "{} --attrs {attrs}: {base_entries}-entry baseline {base} bytes ({})",
                gate.name,
                limit_text(gate.baseline_cap, "cap")
            );
            if let Some(cap) = gate.baseline_cap {
                assert!(
                    base <= cap,
                    "{} --attrs {attrs}: the baseline is over {cap} bytes",
                    gate.name
                );
            }
            for &(tree, budget) in rows {
                let root = trees.join(tree);
                if !root.is_dir() {
                    eprintln!("skipped {tree}: not built under {}", trees.display());
                    continue;
                }
                let (entries, peaks) = measure(&root, attrs, tree);
                let above = entries - base_entries;
                let peak = peaks[2];
                let per_entry = peak.saturating_sub(base);
                let runs: Vec<String> = peaks
                    .iter()
                    .map(|&p| tenths(p.saturating_sub(base), above))
                    .collect();
                eprintln!(
                    "{tree} {} --attrs {attrs}: {entries} entries, median peak {peak} bytes, {} bytes per entry above a {base_entries}-entry scan's {base} (runs {}; {}); {} bytes per entry in all",
                    gate.name,
                    tenths(per_entry, above),
                    runs.join(", "),
                    limit_text(budget, "budget"),
                    tenths(peak, entries)
                );
                if let Some(budget) = budget {
                    assert!(
                        per_entry * 10 / above <= budget * 10,
                        "{tree} {} --attrs {attrs}: over {budget} bytes per entry",
                        gate.name
                    );
                }
                measured += 1;
                // A pass with --save leaves seven files for the tree (the
                // run that counts its entries, the warmup and five runs),
                // each the size of an index of it.
                let _ = fs::remove_dir_all(env.index_dir().join("scans"));
            }
        }
        if let Some(warning) = pending_warning(gate) {
            eprintln!("{warning}");
        }
    }
    assert!(
        measured > 0 || named.is_none(),
        "no bench tree is built under {}",
        trees.display()
    );
}

/// A tree's budget: its name, and its bytes per entry above the small
/// scan's peak, [`None`] until one is set.
type TreeBudget = (&'static str, Option<u64>);

/// An attribute level's budgets, one for each tree.
type AttrsBudgets = (&'static str, [TreeBudget; 3]);

/// One pass of the peak RSS gate: a `scan` command and its limits.
struct RssGate {
    /// What the report calls the command.
    name: &'static str,
    /// `scan`'s flags beyond the gate's own.
    flags: &'static [&'static str],
    /// The budgets of the two attribute levels.
    budgets: [AttrsBudgets; 2],
    /// The most the small scan's peak may be, in bytes, the fixed cost of
    /// any run of this command, which nothing bounded (the implementation
    /// audit, 3.3). [`None`] is a cap not yet set.
    baseline_cap: Option<u64>,
}

/// The gate's passes. `scan` holds P1-TEST-01's budgets. `scan --save`, what
/// acceptance target 5 names, holds budgets of its own (P2-IDX-07): the
/// higher of bench-linux's two medians in the nightlies of 2026-11-17 and
/// 2026-11-18 (runs 44055647418 and 44242692726, both of a8b32350), plus 10%
/// and rounded up to a whole byte, as Gate 1 → 2 tightened its budgets to
/// what was measured. Those medians were 101.8, 95.3 and 92.8 bytes per entry
/// on T1, T2 and T3 with basic attributes, and 129.0, 124.0 and 118.9 with
/// `--attrs full`; no median moved by more than 5.8% from one night to the
/// other (T3, basic), inside the margin. One set of budgets holds both
/// platforms, and macOS has no `--save` figures yet (bench-macos is paused,
/// `docs/runners.md`): its first nightly's figures confirm these budgets or
/// raise them.
///
/// The `--save` pass's cap stays unset, as `scan`'s does. The small scan's
/// peak is the fixed cost of a run on the machine, which differs with the
/// platform and the number of cores: with `--save` bench-linux's medians were
/// 9.57 to 10.09 MB, and on the same small tree a release build on an arm64
/// Mac (18 cores, 16 workers) measured 13.60 to 13.93 MB outside the nightly,
/// so a cap set from Linux's figures would fail macOS with nothing changed.
/// It waits for macOS's nightly figures.
const RSS_GATES: [RssGate; 2] = [
    RssGate {
        name: "scan",
        flags: &[],
        budgets: [
            (
                "basic",
                [("T1", Some(100)), ("T2", Some(100)), ("T3", Some(130))],
            ),
            (
                "full",
                [("T1", Some(130)), ("T2", Some(130)), ("T3", Some(160))],
            ),
        ],
        baseline_cap: None,
    },
    RssGate {
        name: "scan --save",
        flags: &["--save"],
        budgets: [
            (
                "basic",
                [("T1", Some(112)), ("T2", Some(105)), ("T3", Some(103))],
            ),
            (
                "full",
                [("T1", Some(142)), ("T2", Some(137)), ("T3", Some(131))],
            ),
        ],
        baseline_cap: None,
    },
];

/// A limit as the report prints it.
fn limit_text(limit: Option<u64>, what: &str) -> String {
    limit.map_or_else(
        || format!("{what} pending"),
        |limit| format!("{what} {limit}"),
    )
}

/// The limits of `gate` not yet set, as the report names them.
fn pending_limits(gate: &RssGate) -> Vec<String> {
    let cap = gate
        .baseline_cap
        .is_none()
        .then(|| "the small scan's cap".to_owned());
    let budgets = gate.budgets.iter().flat_map(|(attrs, rows)| {
        rows.iter()
            .filter(|(_, budget)| budget.is_none())
            .map(move |(tree, _)| format!("{tree} --attrs {attrs}"))
    });
    cap.into_iter().chain(budgets).collect()
}

/// The annotation for a pass with a budget or a cap not yet set, which the
/// nightly's run page shows beside its figures: a limit that is not enforced
/// must be named, and the limits that are must not be doubted.
fn pending_warning(gate: &RssGate) -> Option<String> {
    let pending = pending_limits(gate);
    (!pending.is_empty()).then(|| {
        format!(
            "::warning title=Peak RSS::`{}`: not enforced, no limit set yet (P2-IDX-07): {}; set from this nightly's figures",
            gate.name,
            pending.join(", ")
        )
    })
}

/// The command hyperfine measures.
fn rss_command(bin: &str, root: &str, attrs: &str, flags: &[&str]) -> String {
    let mut command = format!(
        "{} scan --attrs {attrs} --json --treemap never",
        shell_quote(bin)
    );
    for flag in flags {
        command.push(' ');
        command.push_str(flag);
    }
    command.push(' ');
    command.push_str(&shell_quote(root));
    command
}

#[test]
fn p2_idx_07_the_rss_gate_runs_scan_save_and_says_when_a_limit_is_pending() {
    let save = RSS_GATES
        .iter()
        .find(|gate| gate.flags == ["--save"])
        .expect("a pass with --save");
    assert_eq!(
        rss_command("bin", "/root", "basic", save.flags),
        "'bin' scan --attrs basic --json --treemap never --save '/root'"
    );
    // The --save pass holds every tree at both levels to a budget; its cap
    // alone waits for macOS's figures.
    assert_eq!(pending_limits(save), ["the small scan's cap"]);
    // A limit not set is reported, a limit set is not.
    let all_set = RssGate {
        name: "set",
        flags: &[],
        budgets: [
            ("basic", [("T1", Some(1)), ("T2", Some(1)), ("T3", Some(1))]),
            ("full", [("T1", Some(1)), ("T2", Some(1)), ("T3", Some(1))]),
        ],
        baseline_cap: Some(1),
    };
    assert!(pending_warning(&all_set).is_none());
    let one_missing = RssGate {
        budgets: [
            ("basic", [("T1", Some(1)), ("T2", None), ("T3", Some(1))]),
            ("full", [("T1", Some(1)), ("T2", Some(1)), ("T3", Some(1))]),
        ],
        ..all_set
    };
    let warning = pending_warning(&one_missing).expect("a pending budget warns");
    assert!(warning.starts_with("::warning title="), "{warning}");
    assert!(warning.contains("T2 --attrs basic"), "{warning}");
    assert!(!warning.contains("T1"), "only what is pending: {warning}");
    assert!(!warning.contains("cap"), "only what is pending: {warning}");
    // A pass whose budgets are set and whose cap is not, as `scan` has been:
    // it names the cap alone, and does not say it enforced nothing.
    let cap_missing = RssGate {
        baseline_cap: None,
        budgets: all_set.budgets,
        ..one_missing
    };
    let warning = pending_warning(&cap_missing).expect("a pending cap warns");
    assert!(warning.contains("the small scan's cap"), "{warning}");
    assert!(!warning.contains("--attrs"), "only the cap: {warning}");
    assert!(!warning.contains("enforced nothing"), "{warning}");
    // Every limit pending names them all.
    let none_set = RssGate {
        budgets: [
            ("basic", [("T1", None), ("T2", None), ("T3", None)]),
            ("full", [("T1", None), ("T2", None), ("T3", None)]),
        ],
        ..cap_missing
    };
    let warning = pending_warning(&none_set).expect("pending limits warn");
    assert!(warning.contains("the small scan's cap"), "{warning}");
    for attrs in ["basic", "full"] {
        for tree in ["T1", "T2", "T3"] {
            let limit = format!("{tree} --attrs {attrs}");
            assert!(warning.contains(&limit), "{limit}: {warning}");
        }
    }
    assert_eq!(limit_text(None, "budget"), "budget pending");
    assert_eq!(limit_text(Some(100), "budget"), "budget 100");
}

/// A `--json` run of `gate`'s command on `root` by `bin`: its entries, and
/// the peak RSS of each of five `scan --attrs <attrs>` runs under hyperfine,
/// lowest first.
fn rss_peaks(
    env: &TestEnv,
    hyperfine: &OsString,
    bin: &OsString,
    root: &Path,
    attrs: &str,
    name: &str,
    gate: &RssGate,
) -> (u64, Vec<u64>) {
    let mut args = vec!["--attrs", attrs, "--treemap", "never"];
    args.extend_from_slice(gate.flags);
    let scan = &scan_json(env, &args, root)["scan"];
    let entries = scan["file_count"].as_u64().unwrap() + scan["dir_count"].as_u64().unwrap();
    let suffix = if gate.flags.is_empty() { "" } else { "-save" };
    let export = env.tmp_dir().join(format!("{name}-{attrs}{suffix}.json"));
    let command = rss_command(
        &bin.to_string_lossy(),
        &root.to_string_lossy(),
        attrs,
        gate.flags,
    );
    let out = env
        .command(hyperfine)
        .args(["-N", "--runs", "5", "--warmup", "1", "--style", "none"])
        .args(["--metrics", "time_wall_clock,memory_peak_resident"])
        .arg("--export-json")
        .arg(&export)
        .arg(&command)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "hyperfine: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&export).unwrap()).unwrap();
    // Byte counts well inside f64's integers.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mut peaks: Vec<u64> = result["results"][0]["measurements"]
        .as_array()
        .map(|runs| {
            runs.iter()
                .filter_map(|run| run["memory_peak_resident"]["value"].as_f64())
                .map(|peak| peak as u64)
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        peaks.len(),
        5,
        "hyperfine 2.x reports memory_peak_resident for each run"
    );
    peaks.sort_unstable();
    (entries, peaks)
}

/// The most a list verb's `--all` may hold at its peak, in bytes per entry
/// of the tree, once its rows are written as they are built (P2-QRY-13):
/// ranking every row still holds a sort key and a path for each, about 200
/// bytes per entry of T2 on an arm64 Mac (`top --files --all`, 202 MB),
/// where holding every row built took 870 (761 MB, the 2026-11-09 audit).
const STREAMED_ALL_BUDGET: u64 = 300;

/// P2-QRY-13: `top --files --all` and `stale --all`, as `ndjson`, on a scan
/// of T2 saved first, every file a row: the median peak RSS of three runs
/// under hyperfine stays within [`STREAMED_ALL_BUDGET`] bytes per entry.
/// `HYPERFINE` names the hyperfine to run; T2 is under
/// `DUSCOPE_BENCH_TREES` (which must hold it), else `bench/.trees`.
#[test]
#[ignore = "needs the T2 bench tree and hyperfine; DUSCOPE_TEST_PLATFORM=1"]
fn p2_qry_13_all_streams_its_rows_within_a_peak_rss_budget_on_t2() {
    if !platform_tests() {
        return;
    }
    let env = TestEnv::new();
    let named = std::env::var_os("DUSCOPE_BENCH_TREES");
    let trees = named.clone().map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../bench/.trees"),
        PathBuf::from,
    );
    let root = trees.join("T2");
    if !root.is_dir() {
        assert!(named.is_none(), "T2 is not built under {}", trees.display());
        eprintln!("skipped T2: not built under {}", trees.display());
        return;
    }
    let hyperfine = std::env::var_os("HYPERFINE").unwrap_or_else(|| "hyperfine".into());
    let bin = shipped(&env).to_string_lossy().into_owned();
    let scan = &scan_json(&env, &["--save", "--treemap", "never"], &root)["scan"];
    let id = scan["id"].as_str().unwrap().to_owned();
    let entries = scan["file_count"].as_u64().unwrap() + scan["dir_count"].as_u64().unwrap();
    let index_dir = env.index_dir().to_string_lossy().into_owned();
    let root = root.to_string_lossy().into_owned();
    let verbs: [(&str, &[&str]); 2] = [
        ("top", &["top", "--files"]),
        ("stale", &["stale", "--min-size", "0", "--older-than", "0h"]),
    ];
    for (name, args) in verbs {
        let mut words: Vec<&str> = vec![&bin];
        words.extend_from_slice(args);
        words.extend([root.as_str(), "--all", "--format", "ndjson", "--scan", &id]);
        words.extend(["--index-dir", index_dir.as_str()]);
        let command: Vec<String> = words.iter().map(|w| shell_quote(w)).collect();
        let export = env.tmp_dir().join(format!("{name}-all.json"));
        let out = env
            .command(&hyperfine)
            .args(["-N", "--runs", "3", "--warmup", "0", "--style", "none"])
            .args(["--metrics", "time_wall_clock,memory_peak_resident"])
            .arg("--export-json")
            .arg(&export)
            .args(["--command-name", name])
            .arg(command.join(" "))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "hyperfine: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let result: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&export).unwrap()).unwrap();
        // Byte counts well inside f64's integers.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let mut peaks: Vec<u64> = result["results"][0]["measurements"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|run| run["memory_peak_resident"]["value"].as_f64())
            .map(|peak| peak as u64)
            .collect();
        assert_eq!(peaks.len(), 3, "{result}");
        peaks.sort_unstable();
        let peak = peaks[1];
        eprintln!(
            "{name} --all on T2: {entries} entries, median peak {peak} bytes, {} per entry (budget {STREAMED_ALL_BUDGET}; runs {peaks:?})",
            peak / entries
        );
        assert!(
            peak <= STREAMED_ALL_BUDGET * entries,
            "{name} --all on T2: {peak} bytes is over {STREAMED_ALL_BUDGET} per entry"
        );
    }
}

/// A saved scan of `root` that differs from scan `new` in every file: its
/// ncdu export, by `bin`, imported with each entry's size on disk changed
/// (a 1 written before it). Its id.
fn resized(env: &TestEnv, bin: &str, root: &str, new: &str, index_dir: &str) -> String {
    let ncdu = env.tmp_dir().join("t2.ncdu.json");
    let ncdu_path = ncdu.to_string_lossy().into_owned();
    let out = env
        .command(bin)
        .args(["export", root, "--scan", new, "--format", "ncdu"])
        .args(["-o", &ncdu_path, "--index-dir", index_dir])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = fs::read(&ncdu).unwrap();
    let key: &[u8] = b"\"dsize\":";
    let mut changed = Vec::with_capacity(text.len() + text.len() / 32);
    let mut rest = text.as_slice();
    while let Some(at) = rest.windows(key.len()).position(|w| w == key) {
        changed.extend_from_slice(&rest[..at + key.len()]);
        changed.push(b'1');
        rest = &rest[at + key.len()..];
    }
    changed.extend_from_slice(rest);
    fs::write(&ncdu, changed).unwrap();
    let out = env
        .command(bin)
        .args(["import", &ncdu_path, "--format", "ncdu", "--json"])
        .args(["--index-dir", index_dir])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let imported: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    imported["scan"]["id"].as_str().unwrap().to_owned()
}

/// P2-QRY-14: `tree --all --depth 1000` and `diff --all --min-delta 1`, as
/// `ndjson`, on a scan of T2 saved first, every entry a row of `tree` and
/// every file a row of `diff`: the median peak RSS of three runs under
/// hyperfine stays within [`STREAMED_ALL_BUDGET`] bytes per entry. `diff`
/// compares the scan with its own ncdu export imported with each entry's
/// size on disk changed (a 1 written before it), so that every file has
/// shrunk. `HYPERFINE` names the hyperfine to run; T2 is under
/// `DUSCOPE_BENCH_TREES` (which must hold it), else `bench/.trees`.
/// `by-type` and `caches` are not measured: T2 has seven classes and no
/// cache, and `--all` lifts neither `--examples` nor the rules.
#[test]
#[ignore = "needs the T2 bench tree and hyperfine; DUSCOPE_TEST_PLATFORM=1"]
fn p2_qry_14_tree_and_diff_stream_their_rows_within_a_peak_rss_budget_on_t2() {
    if !platform_tests() {
        return;
    }
    let env = TestEnv::new();
    let named = std::env::var_os("DUSCOPE_BENCH_TREES");
    let trees = named.clone().map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../bench/.trees"),
        PathBuf::from,
    );
    let root = trees.join("T2");
    if !root.is_dir() {
        assert!(named.is_none(), "T2 is not built under {}", trees.display());
        eprintln!("skipped T2: not built under {}", trees.display());
        return;
    }
    let hyperfine = std::env::var_os("HYPERFINE").unwrap_or_else(|| "hyperfine".into());
    let bin = shipped(&env).to_string_lossy().into_owned();
    let scan = &scan_json(&env, &["--save", "--treemap", "never"], &root)["scan"];
    let new = scan["id"].as_str().unwrap().to_owned();
    let entries = scan["file_count"].as_u64().unwrap() + scan["dir_count"].as_u64().unwrap();
    let index_dir = env.index_dir().to_string_lossy().into_owned();
    let root = root.to_string_lossy().into_owned();
    let old = resized(&env, &bin, &root, &new, &index_dir);
    let verbs: [(&str, &[&str]); 2] = [
        ("tree", &["tree", &root, "--depth", "1000", "--scan", &new]),
        ("diff", &["diff", &old, &new, "--min-delta", "1"]),
    ];
    for (name, args) in verbs {
        let mut words: Vec<&str> = vec![&bin];
        words.extend_from_slice(args);
        words.extend(["--all", "--format", "ndjson", "--index-dir", &index_dir]);
        let command: Vec<String> = words.iter().map(|w| shell_quote(w)).collect();
        let export = env.tmp_dir().join(format!("{name}-all.json"));
        let out = env
            .command(&hyperfine)
            .args(["-N", "--runs", "3", "--warmup", "0", "--style", "none"])
            .args(["--metrics", "time_wall_clock,memory_peak_resident"])
            .arg("--export-json")
            .arg(&export)
            .args(["--command-name", name])
            .arg(command.join(" "))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "hyperfine: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let result: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&export).unwrap()).unwrap();
        // Byte counts well inside f64's integers.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let mut peaks: Vec<u64> = result["results"][0]["measurements"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|run| run["memory_peak_resident"]["value"].as_f64())
            .map(|peak| peak as u64)
            .collect();
        assert_eq!(peaks.len(), 3, "{result}");
        peaks.sort_unstable();
        let peak = peaks[1];
        eprintln!(
            "{name} --all on T2: {entries} entries, median peak {peak} bytes, {} per entry (budget {STREAMED_ALL_BUDGET}; runs {peaks:?})",
            peak / entries
        );
        assert!(
            peak <= STREAMED_ALL_BUDGET * entries,
            "{name} --all on T2: {peak} bytes is over {STREAMED_ALL_BUDGET} per entry"
        );
    }
}

/// `text` quoted for the shell hyperfine runs its command in.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// P5-CORE-17: an ncdu export of a chain of `depth` directories named `d`,
/// with `links` entries at its bottom that name one inode (ncdu 1's `ino`
/// and `hlnkc`).
fn links_at_depth(depth: usize, links: usize) -> String {
    let mut export = String::from(
        "[1,0,{\"progname\":\"ncdu\",\"progver\":\"1.15\",\"timestamp\":2114380800},\n\
         [{\"name\":\"/srv/linked\"}",
    );
    export.push_str(&",[{\"name\":\"d\"}".repeat(depth));
    for n in 0..links {
        write!(export, ",{{\"name\":\"l{n:06}\",\"ino\":1,\"hlnkc\":true}}").unwrap();
    }
    export.push_str(&"]".repeat(depth));
    export.push_str("]]\n");
    export
}

/// The names in the index directory's `scans`, sorted: saved scans and
/// temporary files.
fn saved_scans(env: &TestEnv) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(env.index_dir().join("scans"))
        .map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// P5-CORE-17: Ctrl-C stops `import` of a file whose roll-up walked every
/// directory above each hard link for each one, 4,096 directories above
/// 65,536 links: 268 million steps, which held the process for as long
/// after the signal. The signal comes a second in, once the file is read,
/// and earlier where the whole import is done by then; the process exits
/// 130 within two seconds of it and saves nothing.
#[test]
fn p5_core_17_ctrl_c_stops_an_import_of_links_at_depth_within_2_s() {
    let env = TestEnv::new();
    let file = env.work_dir().join("links.json");
    fs::write(&file, links_at_depth(4096, 65_536)).unwrap();
    // macOS checks a newly built binary on its first launch.
    duscope(&env).arg("--version").assert().success();
    let bound = Duration::from_secs(2);
    let mut wait = 1000;
    for _ in 0..9 {
        let before = saved_scans(&env);
        let mut child = env
            .cmd()
            .arg("import")
            .arg(&file)
            .arg("--json")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        thread::sleep(Duration::from_millis(wait));
        StdCommand::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap();
        let signalled = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if signalled.elapsed() > bound {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the import ran on {bound:?} after Ctrl-C, sent {wait} ms in");
            }
            thread::sleep(Duration::from_millis(5));
        };
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        match status.code() {
            // The import was saved before the signal came.
            Some(0) => {
                eprintln!("the import was done within {wait} ms; trying sooner");
                wait /= 2;
            }
            // The signal came before the process could take it.
            None => {
                eprintln!("the signal came before the import began at {wait} ms; trying later");
                wait *= 2;
            }
            Some(code) => {
                assert_eq!(code, 130, "{stderr}");
                assert!(stderr.ends_with("duscope: interrupted\n"), "{stderr}");
                assert_eq!(saved_scans(&env), before, "no .db, no .db.tmp-*");
                return;
            }
        }
    }
    panic!("no import was under way when the signal came");
}
