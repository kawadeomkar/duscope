//! The race loops run each night: the ignored tests that race a change of
//! the tree against what duscope does with it, thousands of times, and fail
//! on any answer the change led astray. `just stress` runs them by exact
//! name, in release, and nightly-fuzz.yml's `stress` job runs `just stress`
//! on GitHub's Linux and macOS runners. A race loop is an `#[ignore]`d test
//! whose reason calls it one: a word of it begins with `race`, or is
//! `stress`, or the reason says the test is run by hand.
//!
//! A loop whose reason says none of these is not lost where loops are kept:
//! in a file that holds a race loop, every other ignored test must be run by
//! name from the justfile or a workflow, or be started in a child process by
//! a test of its file, and a test that is neither fails the check.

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
    let reason = reason.to_lowercase();
    reason.contains("by hand")
        || reason
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word.starts_with("race") || word == "stress")
}

/// An `#[ignore]`d test of the workspace's crates or the binary.
struct Ignored {
    file: PathBuf,
    name: String,
    reason: String,
}

impl Ignored {
    /// Whether it is in a macOS module (`platform/macos/`), which Linux
    /// does not build.
    fn macos(&self) -> bool {
        self.file.to_string_lossy().contains("/platform/macos/")
    }
}

/// Every `#[ignore = "..."]` test below crates/ and duscope/.
fn ignored() -> Vec<Ignored> {
    let mut files = Vec::new();
    sources(&root().join("crates"), &mut files);
    sources(&root().join("duscope"), &mut files);
    let mut tests = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        for (at, _) in text.match_indices("#[ignore = \"") {
            let rest = &text[at + "#[ignore = \"".len()..];
            let reason = rest[..rest.find("\"]").unwrap()].to_owned();
            let after = &rest[rest.find("fn ").unwrap() + "fn ".len()..];
            let name = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            tests.push(Ignored {
                file: file.clone(),
                name,
                reason,
            });
        }
    }
    tests
}

/// The race loops, each by its name, with whether it is in a macOS module.
fn race_loops() -> BTreeSet<(String, bool)> {
    ignored()
        .into_iter()
        .filter(|test| is_race_loop(&test.reason))
        .map(|test| {
            let macos = test.macos();
            (test.name, macos)
        })
        .collect()
}

/// How many times `name` stands in `text` as a whole name, not as a part of
/// a longer one.
fn mentions(text: &str, name: &str) -> usize {
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(name)
        .filter(|(at, _)| {
            !text[..*at].ends_with(part) && !text[at + name.len()..].starts_with(part)
        })
        .count()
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
        "swaps a link 5,000 times, run by hand",
    ] {
        assert!(is_race_loop(reason), "{reason}");
    }
    for reason in [
        "mounts loop devices, tmpfs and a bind mount as root; DUSCOPE_TEST_PLATFORM=1",
        "traces the walk",
        "attaches a disk image; DUSCOPE_TEST_PLATFORM=1",
        "run in a child process by p1_walk_02_emfile_parks_until_a_descriptor_frees",
        "a timing; run in a release build by name",
        "wrote tests/fixtures/index/v2.0.db once; run only to see how",
    ] {
        assert!(!is_race_loop(reason), "{reason}");
    }
}

#[test]
fn p5_sec_22b_an_ignored_test_beside_a_race_loop_is_one_or_runs_by_name() {
    let mut named = read("justfile");
    for entry in fs::read_dir(root().join(".github/workflows")).unwrap() {
        named.push_str(&fs::read_to_string(entry.unwrap().path()).unwrap());
    }
    let tests = ignored();
    let homes: BTreeSet<&Path> = tests
        .iter()
        .filter(|test| is_race_loop(&test.reason))
        .map(|test| test.file.as_path())
        .collect();
    assert!(homes.len() >= 4, "the race loops' files: {homes:?}");
    let mut lost = Vec::new();
    for test in tests
        .iter()
        .filter(|test| homes.contains(test.file.as_path()))
    {
        let text = fs::read_to_string(&test.file).unwrap();
        // Run by name from a recipe or a job (`just stress` among them), or
        // started by a test of its file, which names it a second time.
        if mentions(&named, &test.name) == 0 && mentions(&text, &test.name) < 2 {
            lost.push(format!(
                "{}: {} ({:?})",
                test.file.strip_prefix(root()).unwrap().display(),
                test.name,
                test.reason
            ));
        }
    }
    assert!(
        lost.is_empty(),
        "ignored beside a race loop, and run by no recipe, job or test: {lost:#?}; \
         a race loop goes in `just stress`, and its reason says it is one"
    );
}
