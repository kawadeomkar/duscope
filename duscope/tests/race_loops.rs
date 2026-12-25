//! The race loops run each night: the ignored tests that race a change of
//! the tree against what duscope does with it, thousands of times, and fail
//! on any answer the change led astray. `just stress` runs them by exact
//! name, in release, and nightly-fuzz.yml's `stress` job runs `just stress`
//! on GitHub's Linux and macOS runners. A race loop is an `#[ignore]`d test
//! whose reason calls it one: a word of it begins with `race`, or is
//! `stress`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let path = root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The `.rs` files below `dir`, recursively.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// Whether an `#[ignore]` reason calls its test a race loop.
fn is_race_loop(reason: &str) -> bool {
    reason
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word.starts_with("race") || word == "stress")
}

/// The race loops of the workspace's crates and the binary, each by its
/// name, with whether it is in a macOS module (`platform/macos/`), which
/// Linux does not build.
fn race_loops() -> BTreeSet<(String, bool)> {
    let mut files = Vec::new();
    sources(&root().join("crates"), &mut files);
    sources(&root().join("duscope"), &mut files);
    let mut loops = BTreeSet::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        for (at, _) in text.match_indices("#[ignore = \"") {
            let rest = &text[at + "#[ignore = \"".len()..];
            let reason = &rest[..rest.find("\"]").unwrap()];
            if !is_race_loop(reason) {
                continue;
            }
            let after = &rest[rest.find("fn ").unwrap() + "fn ".len()..];
            let name: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let macos = file.to_string_lossy().contains("/platform/macos/");
            loops.insert((name, macos));
        }
    }
    loops
}

/// The lines of the justfile recipe `name`: its body, indented.
fn recipe(justfile: &str, name: &str) -> Vec<String> {
    justfile
        .lines()
        .skip_while(|line| *line != format!("{name}:"))
        .skip(1)
        .take_while(|line| line.starts_with(' ') || line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The lines of the job `id` in `workflow`: from its key, indented by two
/// spaces under `jobs:`, to the next job's.
fn job<'a>(workflow: &'a str, id: &str) -> Vec<&'a str> {
    let key = format!("  {id}:");
    let mut lines = workflow.lines().skip_while(|line| *line != key);
    let first = lines.next().unwrap_or_else(|| panic!("no job `{id}`"));
    std::iter::once(first)
        .chain(lines.take_while(|line| {
            line.is_empty() || line.starts_with("    ") || line.trim_start().starts_with('#')
        }))
        .collect()
}

#[test]
fn p5_sec_22b_just_stress_runs_every_race_loop_in_release() {
    let loops = race_loops();
    assert!(loops.len() >= 6, "the race loops found: {loops:?}");
    let body = recipe(&read("justfile"), "stress");
    // The names between `tests=(` and `)`, each by the end of its path.
    let listed: BTreeSet<String> = body
        .iter()
        .map(|line| line.trim())
        .skip_while(|line| *line != "tests=(")
        .skip(1)
        .take_while(|line| *line != ")")
        .map(|name| name.rsplit("::").next().unwrap().to_owned())
        .collect();
    let names: BTreeSet<String> = loops.iter().map(|(name, _)| name.clone()).collect();
    assert_eq!(
        listed, names,
        "just stress lists other tests than the race loops"
    );
    let body = body.join("\n");
    for needed in [
        "cargo test --release --locked --no-fail-fast",
        "--ignored --exact",
        "DUSCOPE_TEST_PLATFORM=1",
        "DUSCOPE_TEST_STRESS=1",
    ] {
        assert!(body.contains(needed), "just stress lacks {needed:?}");
    }
    // The count it checks on each platform: Linux builds no macOS loop.
    let linux = loops.iter().filter(|(_, macos)| !macos).count();
    assert!(
        body.contains(&format!("Darwin) expected={} ;;", loops.len())),
        "just stress expects other than {} loops on macOS",
        loops.len()
    );
    assert!(
        body.contains(&format!("*) expected={linux} ;;")),
        "just stress expects other than {linux} loops on Linux"
    );
}

#[test]
fn p5_sec_22b_the_nightly_stress_job_runs_just_stress_on_both_platforms() {
    let workflow = read(".github/workflows/nightly-fuzz.yml");
    let stress = job(&workflow, "stress");
    let code: Vec<&str> = stress
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.starts_with('#'))
        .collect();
    for needed in [
        "os: [ubuntu-24.04, macos-26]",
        "runs-on: ${{ matrix.os }}",
        "run: just stress",
    ] {
        assert!(code.contains(&needed), "the stress job lacks `{needed}`");
    }
    assert!(
        code.iter()
            .any(|line| line.starts_with("timeout-minutes: ")),
        "the stress job has no timeout"
    );
    // A read-only token, and nothing that files an issue: the report job
    // reads the fuzzing jobs' outputs alone.
    assert!(
        !code.iter().any(|line| line.ends_with(": write")),
        "the stress job writes"
    );
    assert!(
        !workflow.contains("needs: stress") && !workflow.contains("needs: [fuzz, stress]"),
        "a job reads the stress job's result"
    );
}

#[test]
fn p5_sec_22b_a_race_loop_is_an_ignored_test_whose_reason_says_so() {
    for reason in [
        "a race loop, run by hand",
        "races a link swap through 2,000 runs, about 20 s",
        "a stress test run by hand: DUSCOPE_TEST_STRESS=1 (see the file's doc)",
    ] {
        assert!(is_race_loop(reason), "{reason}");
    }
    for reason in [
        "mounts loop devices, tmpfs and a bind mount as root; DUSCOPE_TEST_PLATFORM=1",
        "traces the walk",
        "attaches a disk image; DUSCOPE_TEST_PLATFORM=1",
    ] {
        assert!(!is_race_loop(reason), "{reason}");
    }
}
