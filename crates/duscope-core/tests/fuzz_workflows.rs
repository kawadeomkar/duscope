//! P2-TEST-01: every fuzz target runs in CI. ci.yml's fuzz-smoke runs each
//! target of `fuzz/Cargo.toml` for 60 s on main and on the pull requests into
//! it, and nightly-fuzz.yml for ten minutes each night, on the dated nightly
//! the justfile pins; only nightly-fuzz.yml's report job may write issues.
//!
//! P5-TEST-02: what nightly-fuzz.yml and ci.yml's fuzz-smoke find stays
//! private. The repository's runs are public: their logs, artifacts, caches and
//! issues say that a target failed and how, never on what input.
//!
//! The workflows are read as text, as duscope's `ci_workflow.rs` reads them,
//! and the steps that handle a finding are run under bash with stub commands.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Output;

use duscope_testkit::TestEnv;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> String {
    let path = root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The `[[bin]]` targets of `fuzz/Cargo.toml`, with their paths.
fn targets() -> Vec<(String, String)> {
    let manifest: toml::Table = toml::from_str(&read("fuzz/Cargo.toml")).unwrap();
    let mut targets: Vec<(String, String)> = manifest["bin"]
        .as_array()
        .unwrap()
        .iter()
        .map(|bin| {
            (
                bin["name"].as_str().unwrap().to_owned(),
                bin["path"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    targets.sort();
    targets
}

/// The values of the one `target: [...]` matrix line in `workflow`.
fn matrix(workflow: &str) -> Vec<String> {
    let lines: Vec<&str> = workflow
        .lines()
        .filter(|line| line.trim_start().starts_with("target: ["))
        .collect();
    assert_eq!(lines.len(), 1, "one target matrix: {lines:?}");
    let list = lines[0]
        .split('[')
        .nth(1)
        .unwrap()
        .split(']')
        .next()
        .unwrap();
    let mut values: Vec<String> = list.split(',').map(|v| v.trim().to_owned()).collect();
    values.sort();
    values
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
fn p2_test_01_every_fuzz_target_runs_in_both_workflows() {
    let targets = targets();
    let names: Vec<String> = targets.iter().map(|(name, _)| name.clone()).collect();
    for name in ["sql", "ncdu", "gdu", "gpscan", "args"] {
        assert!(names.iter().any(|n| n == name), "no {name} target");
    }
    for (name, path) in &targets {
        assert!(
            root().join("fuzz").join(path).is_file(),
            "the {name} target has no {path}"
        );
    }
    let ci = read(".github/workflows/ci.yml");
    let nightly = read(".github/workflows/nightly-fuzz.yml");
    assert_eq!(matrix(&job(&ci, "fuzz-smoke").join("\n")), names, "ci.yml");
    assert_eq!(matrix(&nightly), names, "nightly-fuzz.yml");
    // The same recipe, 60 s and ten minutes.
    assert!(
        job(&ci, "fuzz-smoke")
            .iter()
            .any(|l| l.trim() == "run: just fuzz \"$TARGET\" 60")
    );
    assert!(
        job(&nightly, "fuzz")
            .iter()
            .any(|l| l.trim() == "run: just fuzz \"$TARGET\" 600")
    );
    for (file, workflow) in [("ci.yml", &ci), ("nightly-fuzz.yml", &nightly)] {
        let id = if file == "ci.yml" {
            "fuzz-smoke"
        } else {
            "fuzz"
        };
        assert!(
            job(workflow, id)
                .iter()
                .any(|l| l.trim() == "runs-on: ubuntu-24.04"),
            "{file}: {id} runs on ubuntu-24.04"
        );
    }
    // A dated nightly, so a run reproduces.
    let justfile = read("justfile");
    let pin = justfile
        .lines()
        .find_map(|line| line.strip_prefix("fuzz_toolchain := "))
        .unwrap()
        .trim_matches('"');
    let date = pin.strip_prefix("nightly-").unwrap();
    assert!(
        date.len() == 10 && date.bytes().filter(|b| *b == b'-').count() == 2,
        "{pin} is not nightly-YYYY-MM-DD"
    );
}

#[test]
fn p2_test_01_nightly_fuzz_runs_each_night_and_only_its_report_writes() {
    let workflow = read(".github/workflows/nightly-fuzz.yml");
    let on: Vec<&str> = workflow
        .lines()
        .skip_while(|line| *line != "on:")
        .skip(1)
        .take_while(|line| line.starts_with(' ') || line.is_empty())
        .filter(|line| line.starts_with("  ") && !line.starts_with("   "))
        .map(str::trim)
        .collect();
    assert_eq!(on, ["schedule:", "workflow_dispatch:"], "its triggers");
    assert!(workflow.contains("- cron: "));
    let top: Vec<&str> = workflow
        .lines()
        .skip_while(|line| *line != "permissions:")
        .skip(1)
        .take_while(|line| line.starts_with(' '))
        .collect();
    assert_eq!(
        top,
        ["  contents: read"],
        "the workflow-wide token is read-only"
    );
    let writes = |id: &str| -> Vec<String> {
        job(&workflow, id)
            .iter()
            .filter(|l| !l.trim_start().starts_with('#'))
            .map(|l| l.trim().to_owned())
            .filter(|l| l.ends_with(": write"))
            .collect()
    };
    assert!(writes("fuzz").is_empty(), "the fuzzing jobs write nothing");
    assert_eq!(writes("report"), ["issues: write"]);
    let report = job(&workflow, "report").join("\n");
    assert!(report.contains("needs: fuzz"));
    assert!(report.contains("needs.fuzz.result == 'failure'"));
    assert!(report.contains("gh issue create") && report.contains("--label fuzz"));
    assert!(
        !report.contains("base64"),
        "the input stays out of the issue"
    );
}

const NIGHTLY: &str = ".github/workflows/nightly-fuzz.yml";

/// The lines of the step named `name` in the job `id`: from its `- name:` to
/// the next step, without the blank lines after it.
fn step<'a>(workflow: &'a str, id: &str, name: &str) -> Vec<&'a str> {
    let first = format!("      - name: {name}");
    let mut lines = job(workflow, id)
        .into_iter()
        .skip_while(|line| *line != first);
    let head = lines
        .next()
        .unwrap_or_else(|| panic!("{id}: no step `{name}`"));
    let mut step: Vec<&str> = std::iter::once(head)
        .chain(lines.take_while(|line| !line.starts_with("      - ")))
        .collect();
    while step.last().is_some_and(|line| line.is_empty()) {
        step.pop();
    }
    step
}

/// The value of the step's own key `key`.
fn key<'a>(step: &[&'a str], key: &str) -> &'a str {
    let prefix = format!("        {key}: ");
    step.iter()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("no `{key}` in {step:?}"))
}

/// The step's `run`, as one line or as a dedented `run: |` block.
fn script(step: &[&str]) -> String {
    let run = key(step, "run");
    if run != "|" {
        return format!("{run}\n");
    }
    step.iter()
        .skip_while(|line| line.trim() != "run: |")
        .skip(1)
        .take_while(|line| line.trim().is_empty() || line.starts_with("          "))
        .flat_map(|line| [line.get(10..).unwrap_or_default(), "\n"])
        .collect()
}

/// A runner's workspace in a test's work directory: the checkout's fuzz/, the
/// stub commands, `$RUNNER_TEMP` and the files a step reports through.
struct Runner {
    env: TestEnv,
    /// The steps' variables, over the test environment's.
    vars: BTreeMap<&'static str, String>,
}

impl Runner {
    fn new(stubs: &[(&str, &str)]) -> Runner {
        let env = TestEnv::new();
        let dir = env.work_dir();
        for made in ["bin", "fuzz", "temp", "scripts"] {
            fs::create_dir(dir.join(made)).unwrap();
        }
        for (name, body) in stubs {
            let path = dir.join("bin").join(name);
            fs::write(&path, format!("#!/usr/bin/env bash\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut path = vec![dir.join("bin")];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        let path = std::env::join_paths(path).unwrap();
        let file = |name: &str| dir.join(name).to_str().unwrap().to_owned();
        let vars = BTreeMap::from([
            ("PATH", path.to_str().unwrap().to_owned()),
            ("RUNNER_TEMP", file("temp")),
            ("GITHUB_OUTPUT", file("output")),
            ("GITHUB_STEP_SUMMARY", file("summary")),
            ("GITHUB_WORKSPACE", file("")),
            ("TARGET", "sql".to_owned()),
        ]);
        Runner { env, vars }
    }

    /// Runs the step as the runner does, under its own `shell` if it has one.
    fn run(&self, step: &[&str]) -> Output {
        let dir = self.env.work_dir();
        fs::write(dir.join("step.sh"), script(step)).unwrap();
        let shell = if step.iter().any(|line| line.trim().starts_with("shell: ")) {
            key(step, "shell")
        } else {
            "bash --noprofile --norc -eo pipefail {0}"
        };
        let mut words = shell.split(' ').map(|word| word.replace("{0}", "step.sh"));
        let mut command = self.env.command(words.next().unwrap());
        for word in words {
            if word.starts_with("scripts/") {
                fs::copy(root().join(&word), dir.join(&word)).unwrap();
            }
            command.arg(word);
        }
        command.envs(&self.vars).output().unwrap()
    }

    /// A file of the workspace, empty when there is none.
    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.env.work_dir().join(relative)).unwrap_or_default()
    }
}

/// `just fuzz` as libFuzzer fails it: the input and the stack in its output,
/// and the input in fuzz/artifacts/ under `$FOUND`.
const JUST: &str = r#"echo "panicked at SECRET: $*"; echo "Base64: SECRET" >&2
for found in $FOUND; do
  mkdir -p fuzz/artifacts/sql
  echo SECRET > "fuzz/artifacts/sql/$found"
done
exit "$STATUS""#;

/// `age -r RECIPIENT -o FILE` and `age -r RECIPIENT`, which only label what they read.
const AGE: &str = r#"echo "$2" >> age.log
[[ $1 == -r && $2 == age1* ]] || exit 1
if [[ ${3:-} == -o ]]; then exec > "$4"; fi
echo "to $2"; cat"#;

fn fuzzing_step(workflow: &str) -> Vec<&str> {
    step(
        workflow,
        "fuzz",
        "just fuzz ${{ matrix.target }} (ten minutes)",
    )
}

#[test]
fn p5_test_02_the_fuzzing_step_prints_one_line_and_its_output_goes_to_a_file() {
    let workflow = read(NIGHTLY);
    let step = fuzzing_step(&workflow);
    for (found, kind) in [
        ("crash-da39", "crash"),
        ("leak-da39", "leak"),
        ("timeout-da39", "timeout"),
        ("oom-da39", "out of memory"),
        // A slow input is no failure, and does not hide the one that is.
        ("crash-da39 slow-unit-da39", "crash"),
        ("slow-unit-da39", "no input"),
        ("", "no input"),
    ] {
        let mut runner = Runner::new(&[("just", JUST)]);
        runner.vars.insert("FOUND", found.to_owned());
        runner.vars.insert("STATUS", "1".to_owned());
        let out = runner.run(&step);
        assert!(!out.status.success(), "{found}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("sql failed: {kind}\n")
        );
        assert_eq!(String::from_utf8_lossy(&out.stderr), "");
        assert_eq!(runner.read("output"), format!("kind={kind}\n"));
        assert_eq!(runner.read("summary"), "");
        // The bundle holds the target's directory, inputs or none, as
        // CONTRIBUTING.md's reproduction expects.
        assert!(runner.env.work_dir().join("fuzz/artifacts/sql").is_dir());
        let log = runner.read("fuzz/artifacts/sql.log");
        assert!(log.contains("panicked at SECRET: fuzz sql 600"), "{log}");
        assert!(log.contains("Base64: SECRET"), "{log}");
    }
    let mut runner = Runner::new(&[("just", JUST)]);
    runner.vars.insert("FOUND", "slow-unit-da39".to_owned());
    runner.vars.insert("STATUS", "0".to_owned());
    let out = runner.run(&step);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "sql passed\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(runner.read("output"), "");
}

#[test]
fn p5_test_02_only_the_encrypted_bundle_is_uploaded() {
    let workflow = read(NIGHTLY);
    let uploads = workflow
        .lines()
        .filter(|line| line.contains("actions/upload-artifact@"));
    assert_eq!(uploads.count(), 1, "one upload");
    let upload = step(&workflow, "fuzz", "Upload the encrypted bundle");
    assert!(
        upload
            .iter()
            .any(|l| l.contains("actions/upload-artifact@"))
    );
    assert_eq!(
        key(&upload, "if"),
        "${{ failure() && steps.bundle.outcome == 'success' }}"
    );
    let path = upload
        .iter()
        .find_map(|line| line.trim().strip_prefix("path: "))
        .unwrap();

    // What the encryption writes there: the input and the log, for the recipient.
    let mut runner = Runner::new(&[("just", JUST), ("age", AGE)]);
    runner.vars.insert("FOUND", "crash-da39".to_owned());
    runner.vars.insert("STATUS", "1".to_owned());
    runner.run(&fuzzing_step(&workflow));
    runner.vars.insert("RECIPIENT", "age1test".to_owned());
    let encrypt = step(&workflow, "fuzz", "Encrypt the input and the log");
    assert_eq!(key(&encrypt, "id"), "bundle");
    let out = runner.run(&encrypt);
    assert!(out.status.success(), "{out:?}");
    let name = path
        .replace("${{ runner.temp }}/", "")
        .replace("${{ matrix.target }}", "sql");
    assert_eq!(name, "fuzz-sql.tar.gz.age");
    let temp = runner.env.work_dir().join("temp");
    let files: Vec<_> = fs::read_dir(&temp)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, [name.as_str()], "the bundle alone");
    let bundle = fs::read(temp.join(&name)).unwrap();
    let archive = bundle.strip_prefix(b"to age1test\n").unwrap();
    fs::write(temp.join("bundle.tar.gz"), archive).unwrap();
    let listed = runner
        .env
        .command("tar")
        .arg("-tzf")
        .arg(temp.join("bundle.tar.gz"))
        .output()
        .unwrap();
    let mut listed: Vec<String> = String::from_utf8(listed.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.ends_with('/'))
        .map(str::to_owned)
        .collect();
    listed.sort();
    assert_eq!(listed, ["artifacts/sql.log", "artifacts/sql/crash-da39"]);
}

#[test]
fn p5_test_02_nothing_is_kept_without_the_recipient() {
    let workflow = read(NIGHTLY);
    let encrypt = step(&workflow, "fuzz", "Encrypt the input and the log");
    assert!(
        encrypt
            .iter()
            .any(|l| l.trim() == "RECIPIENT: ${{ vars.FUZZ_AGE_RECIPIENT }}")
    );
    let mut runner = Runner::new(&[("just", JUST), ("age", AGE)]);
    runner.vars.insert("FOUND", "crash-da39".to_owned());
    runner.vars.insert("STATUS", "1".to_owned());
    runner.run(&fuzzing_step(&workflow));
    runner.vars.insert("RECIPIENT", String::new());
    let out = runner.run(&encrypt);
    assert!(!out.status.success(), "the upload waits for its success");
    assert_eq!(runner.read("age.log"), "", "age never ran");
    let temp = runner.env.work_dir().join("temp");
    assert_eq!(fs::read_dir(temp).unwrap().count(), 0, "nothing to upload");
    let summary = runner.read("summary");
    assert!(
        summary.contains("FUZZ_AGE_RECIPIENT is not set"),
        "{summary}"
    );
    assert!(!format!("{out:?}{summary}").contains("SECRET"));
}

#[test]
fn p5_test_02_a_recipient_age_refuses_fails_before_the_fuzzing() {
    let workflow = read(NIGHTLY);
    let check = step(&workflow, "fuzz", "Check the recipient");
    let mut runner = Runner::new(&[("age", AGE)]);
    for (recipient, passes) in [("age1test", true), ("", true), ("not a key", false)] {
        runner.vars.insert("RECIPIENT", recipient.to_owned());
        let out = runner.run(&check);
        assert_eq!(out.status.success(), passes, "{recipient:?}: {out:?}");
    }
    let order: Vec<usize> = ["Check the recipient", "just fuzz ${{ matrix.target }}"]
        .iter()
        .map(|name| workflow.find(&format!("- name: {name}")).unwrap())
        .collect();
    assert!(order.is_sorted(), "the check comes first");
}

/// `gh` as the report job calls it: it logs its arguments, and finds the issue
/// of the args target open.
const GH: &str = r#"printf '%s\n' "$*" >> gh.log
if [[ $* == "issue list"* && $* == *"the args target"* ]]; then echo 7; fi"#;

/// The issues the report job files and comments on, from `gh.log`.
fn issues(runner: &Runner) -> Vec<String> {
    runner
        .read("gh.log")
        .lines()
        .filter(|l| l.starts_with("issue create") || l.starts_with("issue comment"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn p5_test_02_the_issue_says_the_target_the_run_and_the_kind_alone() {
    let workflow = read(NIGHTLY);
    let job = job(&workflow, "report").join("\n");
    for leaked in ["base64", "cargo fuzz run", "fuzz run", "download-artifact"] {
        assert!(!job.contains(leaked), "the report job has {leaked}");
    }
    let report = step(&workflow, "report", "File each failing target as an issue");
    let mut runner = Runner::new(&[("gh", GH)]);
    runner
        .vars
        .insert("RUN_URL", "https://example.com/1".to_owned());
    runner.vars.insert(
        "FAILED",
        r#"{"args": "{\"kind\":\"timeout\",\"kept\":true}", "sql": "{\"kind\":\"out of memory\",\"kept\":false}"}"#
            .to_owned(),
    );
    let out = runner.run(&report);
    assert!(out.status.success(), "{out:?}");
    let issues = issues(&runner);
    let [args, sql] = &issues[..] else {
        panic!("{issues:?}")
    };
    assert!(args.starts_with("issue comment 7 "), "{args}");
    assert!(sql.starts_with("issue create --title nightly-fuzz: the sql target fails "));
    assert!(sql.contains("--label fuzz"), "{sql}");
    assert!(args.ends_with(
        "--body The `args` fuzz target failed in https://example.com/1: timeout. \
         The run's encrypted artifact `fuzz-args` holds the log and any failing input, for 90 days."
    ));
    assert!(sql.ends_with(
        "--body The `sql` fuzz target failed in https://example.com/1: out of memory. \
         The run kept nothing of it: its log says why."
    ));
    // A job that failed without fuzzing has no output, and no issue.
    let mut runner = Runner::new(&[("gh", GH)]);
    runner.vars.insert("FAILED", "{}".to_owned());
    assert!(runner.run(&report).status.success());
    assert!(!runner.read("gh.log").contains("issue"));
}

/// The jobs of a matrix share their outputs, so each target has one of its own.
#[test]
fn p5_test_02_each_target_tells_the_report_how_it_failed() {
    let workflow = read(NIGHTLY);
    let fuzz = job(&workflow, "fuzz");
    let mut outputs: Vec<&str> = fuzz
        .iter()
        .skip_while(|line| **line != "    outputs:")
        .skip(1)
        .take_while(|line| line.starts_with("      "))
        .map(|line| line.trim())
        .filter(|line| !line.starts_with('#'))
        .collect();
    outputs.sort_unstable();
    let expected: Vec<String> = targets()
        .iter()
        .map(|(name, _)| format!("{name}: ${{{{ steps.failed.outputs.{name} }}}}"))
        .collect();
    assert_eq!(outputs, expected);
    assert_eq!(key(&fuzzing_step(&workflow), "id"), "fuzz");
    assert_eq!(key(&step(&workflow, "fuzz", TELL), "id"), "failed");
    let report = step(&workflow, "report", "File each failing target as an issue");
    assert!(
        report
            .iter()
            .any(|l| l.trim() == "FAILED: ${{ toJSON(needs.fuzz.outputs) }}")
    );
}

/// The step that sets the fuzz job's output for the report job.
const TELL: &str = "Tell the report how the target failed";

/// The issue says the encrypted artifact holds the input only when the run
/// uploaded it: without the recipient, or when the encryption or the upload
/// fails, the run keeps nothing.
#[test]
fn p5_test_02_the_issue_says_a_bundle_is_kept_only_once_it_is_uploaded() {
    let workflow = read(NIGHTLY);
    let upload = step(&workflow, "fuzz", "Upload the encrypted bundle");
    assert_eq!(key(&upload, "id"), "upload");
    // So the upload succeeds only with the bundle.
    assert!(upload.contains(&"          if-no-files-found: error"));
    let tell = step(&workflow, "fuzz", TELL);
    assert_eq!(
        key(&tell, "if"),
        "${{ failure() && steps.fuzz.outcome == 'failure' }}"
    );
    for env in [
        "KIND: ${{ steps.fuzz.outputs.kind }}",
        "KEPT: ${{ steps.upload.outcome == 'success' }}",
    ] {
        assert!(tell.iter().any(|l| l.trim() == env), "{env}");
    }
    let fuzz = job(&workflow, "fuzz");
    let last = fuzz.iter().rev().find(|line| !line.is_empty());
    assert_eq!(last, tell.last(), "it runs last");
    let report = step(&workflow, "report", "File each failing target as an issue");
    for (kept, sentence) in [
        (
            "true",
            "The run's encrypted artifact `fuzz-sql` holds the log and any failing input, for 90 days.",
        ),
        ("false", "The run kept nothing of it: its log says why."),
    ] {
        let mut runner = Runner::new(&[("gh", GH)]);
        runner.vars.insert("KIND", "crash".to_owned());
        runner.vars.insert("KEPT", kept.to_owned());
        let out = runner.run(&tell);
        assert!(out.status.success(), "{out:?}");
        let output = runner.read("output");
        assert_eq!(
            output,
            format!("sql={{\"kind\":\"crash\",\"kept\":{kept}}}\n")
        );
        // The report reads it as GitHub merges the jobs' outputs.
        let (name, value) = output.trim_end().split_once('=').unwrap();
        let failed = serde_json::json!({ name: value }).to_string();
        runner.vars.insert("FAILED", failed);
        runner
            .vars
            .insert("RUN_URL", "https://example.com/1".to_owned());
        assert!(runner.run(&report).status.success());
        let issues = issues(&runner);
        let [issue] = &issues[..] else {
            panic!("{issues:?}")
        };
        assert!(
            issue.ends_with(&format!(
                "--body The `sql` fuzz target failed in https://example.com/1: crash. {sentence}"
            )),
            "{issue}"
        );
    }
}

/// An input lives as long as its bundle, a decision the workflows state.
#[test]
fn p5_test_02_a_bundle_lives_ninety_days() {
    let nightly = read(NIGHTLY);
    let upload = step(&nightly, "fuzz", "Upload the encrypted bundle");
    assert!(
        upload.iter().any(|l| l.trim() == "retention-days: 90"),
        "{upload:?}"
    );
    assert!(fuzzing_section().contains("after 90 days"));
}

/// Every pull request can read the corpus cache, a fork's too. libFuzzer adds
/// an input to the corpus once the target has run it, so a crashing one is
/// there only when an earlier night's input fails now; that run saves nothing,
/// and the earlier night's entry, which holds the input, stays until GitHub
/// evicts it (SECURITY.md).
#[test]
fn p5_test_02_only_a_passing_run_saves_its_corpus() {
    let workflow = read(NIGHTLY);
    let save = step(&workflow, "fuzz", "Save the corpus");
    assert!(save.iter().any(|l| l.contains("actions/cache/save@")));
    assert_eq!(key(&save, "if"), "${{ steps.fuzz.outcome == 'success' }}");
    let paths = workflow
        .lines()
        .filter(|line| line.trim().starts_with("path: fuzz/"));
    for path in paths {
        assert_eq!(path.trim(), "path: fuzz/corpus/${{ matrix.target }}");
    }
}

const CI: &str = ".github/workflows/ci.yml";

/// The steps that keep what a fuzzing job finds, in the order they run, with
/// the fuzzing step between the second and the third.
const KEEPING: [&str; 4] = [
    "Install age",
    "Check the recipient",
    "Encrypt the input and the log",
    "Upload the encrypted bundle",
];

fn smoke_step(ci: &str) -> Vec<&str> {
    step(ci, "fuzz-smoke", "just fuzz ${{ matrix.target }} (60 s)")
}

/// ci.yml's fuzz-smoke runs on pull requests, a fork's among them, on pushes
/// to main and on the schedule, and its log is as public as the nightly's.
#[test]
fn p5_test_02_fuzz_smoke_prints_one_line_and_its_output_goes_to_a_file() {
    let ci = read(CI);
    let step = smoke_step(&ci);
    assert_eq!(key(&step, "id"), "fuzz");
    for (status, line) in [("1", "sql failed: crash\n"), ("0", "sql passed\n")] {
        let mut runner = Runner::new(&[("just", JUST)]);
        runner.vars.insert("FOUND", "crash-da39".to_owned());
        runner.vars.insert("STATUS", status.to_owned());
        let out = runner.run(&step);
        assert_eq!(out.status.success(), status == "0");
        assert_eq!(String::from_utf8_lossy(&out.stdout), line);
        assert_eq!(String::from_utf8_lossy(&out.stderr), "");
        let log = runner.read("fuzz/artifacts/sql.log");
        assert!(log.contains("panicked at SECRET: fuzz sql 60"), "{log}");
        assert!(log.contains("Base64: SECRET"), "{log}");
    }
}

#[test]
fn p5_test_02_both_fuzzing_jobs_keep_a_finding_with_the_same_steps() {
    let nightly = read(NIGHTLY);
    let ci = read(CI);
    for name in KEEPING {
        assert_eq!(
            step(&nightly, "fuzz", name),
            step(&ci, "fuzz-smoke", name),
            "{name}"
        );
    }
    assert_eq!(
        key(&fuzzing_step(&nightly), "shell"),
        key(&smoke_step(&ci), "shell")
    );
    for (workflow, id, fuzzing) in [
        (
            &nightly,
            "fuzz",
            "just fuzz ${{ matrix.target }} (ten minutes)",
        ),
        (&ci, "fuzz-smoke", "just fuzz ${{ matrix.target }} (60 s)"),
    ] {
        let lines = job(workflow, id);
        let at = |name: &str| {
            let line = format!("      - name: {name}");
            lines.iter().position(|l| *l == line).unwrap()
        };
        let order = [
            at(KEEPING[0]),
            at(KEEPING[1]),
            at(fuzzing),
            at(KEEPING[2]),
            at(KEEPING[3]),
        ];
        assert!(order.is_sorted(), "{id}: {order:?}");
    }
}

#[test]
fn p5_test_02_fuzz_smoke_uploads_only_the_encrypted_bundle() {
    let ci = read(CI);
    let uploads: Vec<&str> = job(&ci, "fuzz-smoke")
        .into_iter()
        .filter(|line| line.contains("actions/upload-artifact@"))
        .collect();
    assert_eq!(uploads.len(), 1, "one upload");
    let upload = step(&ci, "fuzz-smoke", "Upload the encrypted bundle");
    assert!(upload.contains(&uploads[0]));
    let mut runner = Runner::new(&[("just", JUST), ("age", AGE)]);
    runner.vars.insert("FOUND", "crash-da39".to_owned());
    runner.vars.insert("STATUS", "1".to_owned());
    runner.run(&smoke_step(&ci));
    runner.vars.insert("RECIPIENT", "age1test".to_owned());
    let out = runner.run(&step(&ci, "fuzz-smoke", "Encrypt the input and the log"));
    assert!(out.status.success(), "{out:?}");
    let temp = runner.env.work_dir().join("temp");
    let files: Vec<_> = fs::read_dir(&temp)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, ["fuzz-sql.tar.gz.age"], "the bundle alone");
    let bundle = fs::read(temp.join("fuzz-sql.tar.gz.age")).unwrap();
    assert!(bundle.starts_with(b"to age1test\n"));
}

/// GitHub withholds secrets from a pull request from a fork, and its
/// documentation does not say whether it withholds variables too, so the job
/// is right either way: with the recipient as on main, and without it.
#[test]
fn p5_test_02_fuzz_smoke_without_the_recipient_keeps_nothing_and_fails() {
    let ci = read(CI);
    let mut runner = Runner::new(&[("just", JUST), ("age", AGE)]);
    runner.vars.insert("RECIPIENT", String::new());
    let check = runner.run(&step(&ci, "fuzz-smoke", "Check the recipient"));
    assert!(check.status.success());
    let warning = String::from_utf8_lossy(&check.stdout);
    assert!(
        warning.starts_with("::warning ") && warning.contains("FUZZ_AGE_RECIPIENT is not set"),
        "{warning}"
    );
    runner.vars.insert("FOUND", "crash-da39".to_owned());
    runner.vars.insert("STATUS", "1".to_owned());
    let fuzz = runner.run(&smoke_step(&ci));
    assert!(!fuzz.status.success(), "the job fails");
    let encrypt = step(&ci, "fuzz-smoke", "Encrypt the input and the log");
    assert_eq!(
        key(&encrypt, "if"),
        "${{ failure() && steps.fuzz.outcome == 'failure' }}"
    );
    let out = runner.run(&encrypt);
    assert!(!out.status.success(), "the upload waits for its success");
    assert_eq!(runner.read("age.log"), "", "age never ran");
    let temp = runner.env.work_dir().join("temp");
    assert_eq!(fs::read_dir(temp).unwrap().count(), 0, "nothing to upload");
    let summary = runner.read("summary");
    assert!(
        summary.contains("FUZZ_AGE_RECIPIENT is not set"),
        "{summary}"
    );
    let all = format!("{check:?}{fuzz:?}{out:?}{summary}");
    assert!(!all.contains("SECRET"), "{all}");
}

/// fuzz-smoke starts from the corpus the nightly runs saved, and saves no
/// cache that could hold an input: rust-cache keeps cargo's directories and
/// fuzz/target, and nothing else, and only on main.
#[test]
fn p5_test_02_fuzz_smoke_keeps_no_input_in_a_cache() {
    let ci = read(CI);
    let smoke = job(&ci, "fuzz-smoke").join("\n");
    assert!(!smoke.contains("actions/cache@") && !smoke.contains("actions/cache/save@"));
    let restore = step(&ci, "fuzz-smoke", "Start from the nightly corpus");
    assert!(restore.iter().any(|l| l.contains("actions/cache/restore@")));
    assert!(!smoke.contains("cache-directories"));
    assert!(smoke.contains("save-if: ${{ github.ref == 'refs/heads/main' }}"));
    let nightly = read(NIGHTLY);
    assert!(
        !job(&nightly, "fuzz")
            .join("\n")
            .contains("cache-directories")
    );
}

/// The fuzzing step's shell keeps its output out of the log, so fuzz-smoke
/// builds the target in a step of its own first, as the nightly does: a
/// target that does not compile shows the compiler's errors in the log.
#[test]
fn p5_test_02_fuzz_smoke_shows_a_build_error_in_its_log() {
    let ci = read(CI);
    let build = step(&ci, "fuzz-smoke", "Build the target");
    assert_eq!(build, step(&read(NIGHTLY), "fuzz", "Build the target"));
    assert!(!build.iter().any(|l| l.trim().starts_with("shell: ")));
    let lines = job(&ci, "fuzz-smoke");
    let at = |name: &str| {
        let line = format!("      - name: {name}");
        lines.iter().position(|l| *l == line).unwrap()
    };
    assert!(at("Build the target") < at("just fuzz ${{ matrix.target }} (60 s)"));
    let cargo = r#"echo "error[E0308]: mismatched types, from $* in ${PWD##*/}" >&2; exit 101"#;
    let just = r#"[[ $* == "--evaluate fuzz_toolchain" ]] && echo nightly-2026-10-23"#;
    let runner = Runner::new(&[("cargo", cargo), ("just", just)]);
    let out = runner.run(&build);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stderr,
        "error[E0308]: mismatched types, from +nightly-2026-10-23 fuzz build sql in fuzz\n"
    );
}

/// CONTRIBUTING.md's "Fuzzing" section.
fn fuzzing_section() -> String {
    read("CONTRIBUTING.md")
        .lines()
        .skip_while(|line| *line != "## Fuzzing")
        .take_while(|line| *line == "## Fuzzing" || !line.starts_with("## "))
        .flat_map(|line| [line, "\n"])
        .collect()
}

/// The section's commands that open a run's bundle, with RUN, TARGET and KEY
/// filled in.
fn reproduction() -> String {
    let section = fuzzing_section();
    let blocks: Vec<&str> = section
        .split("```sh\n")
        .skip(1)
        .filter_map(|block| block.split("```").next())
        .filter(|block| block.contains("age -d"))
        .collect();
    let [block] = blocks[..] else {
        panic!("one block opens a bundle: {blocks:?}")
    };
    block
        .replace("RUN", "7")
        .replace("TARGET", "sql")
        .replace("KEY", "key.txt")
}

/// What `dir` holds, each entry as a file's text, `dir` or a link's target.
fn tree(dir: &Path) -> BTreeMap<PathBuf, String> {
    let mut found = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(next) = todo.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let what = if meta.is_symlink() {
                format!("-> {}", fs::read_link(&path).unwrap().display())
            } else if meta.is_dir() {
                todo.push(path.clone());
                "dir".to_owned()
            } else {
                String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned()
            };
            found.insert(path.strip_prefix(dir).unwrap().to_path_buf(), what);
        }
    }
    found
}

/// A ustar header: the member's name, type and size, and the file a hard link
/// links to.
fn header(name: &str, kind: u8, size: usize, link: &str) -> [u8; 512] {
    fn put(header: &mut [u8; 512], at: usize, text: &[u8]) {
        header[at..at + text.len()].copy_from_slice(text);
    }
    let mut header = [0; 512];
    put(&mut header, 0, name.as_bytes());
    let mode: &[u8] = if kind == b'5' {
        b"0000755\0"
    } else {
        b"0000644\0"
    };
    put(&mut header, 100, mode);
    put(&mut header, 108, b"0000000\0");
    put(&mut header, 116, b"0000000\0");
    put(&mut header, 124, format!("{size:011o}\0").as_bytes());
    put(&mut header, 136, b"15000000000\0");
    put(&mut header, 148, b"        ");
    header[156] = kind;
    put(&mut header, 157, link.as_bytes());
    put(&mut header, 257, b"ustar\x0000");
    let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
    put(&mut header, 148, format!("{sum:06o}\0 ").as_bytes());
    header
}

/// The honest bundle, made by hand, then a hard link that carries data, after
/// a pax header. bsdtar, which writes no such member, lists it as a file whose
/// line ends `link to artifacts/sql.log`, and its extraction writes the data
/// through the link it makes; GNU tar lists it as a hard link.
fn pax_hard_link() -> Vec<u8> {
    let mut tar = Vec::new();
    let mut add = |name: &str, kind: u8, link: &str, data: &[u8]| {
        tar.extend(header(name, kind, data.len(), link));
        tar.extend(data);
        tar.resize(tar.len().next_multiple_of(512), 0);
    };
    add("artifacts/", b'5', "", b"");
    add("artifacts/sql/", b'5', "", b"");
    add("artifacts/sql.log", b'0', "", b"the log\n");
    add("artifacts/sql/crash-1", b'0', "", b"the input\n");
    add("PaxHeader/crash-2", b'x', "", b"15 comment=pax\n");
    add(
        "artifacts/sql/crash-2",
        b'1',
        "artifacts/sql.log",
        b"written through the link\n",
    );
    tar.resize(tar.len() + 1024, 0);
    tar
}

/// A bundle that is no tar archive: an mtree specification, which bsdtar reads
/// whatever `-z` says. Its two entries say directory and file, and carry
/// symbolic links to a directory and a file of `outside`, so bsdtar lists them
/// with `d` and `-`, ending ` -> ` and the link's target. Extracted, they would
/// be links out of the bundle's directory, and the file's mode would be set
/// through its link. GNU tar cannot read it.
fn mtree(outside: &Path) -> String {
    let (dir, file) = (outside.join("dir"), outside.join("secret"));
    for path in [&dir, &file] {
        let text = path.to_str().unwrap();
        assert!(!text.contains(char::is_whitespace), "{text}");
    }
    format!(
        "#mtree\n./artifacts type=dir mode=0755\n\
         ./artifacts/sql type=dir mode=0755 link={}\n\
         ./artifacts/sql.log type=file mode=0755 link={}\n",
        dir.display(),
        file.display(),
    )
}

/// Each path under `dir`, with its permission bits in octal and what `tree`
/// says of it.
fn with_modes(dir: &Path) -> BTreeMap<PathBuf, (String, String)> {
    tree(dir)
        .into_iter()
        .map(|(path, what)| {
            let meta = fs::symlink_metadata(dir.join(&path)).unwrap();
            (
                path,
                (format!("{:04o}", meta.permissions().mode() & 0o7777), what),
            )
        })
        .collect()
}

/// `age` says nothing of who made a bundle, and a pull request's run can
/// upload one of its own making, so CONTRIBUTING's reproduction reads a bundle
/// as data alone: it opens it in a new directory outside the checkout, refuses
/// it when it holds anything but files and directories (a link, whatever its
/// entry's type and whatever the archive's format), takes only the target's
/// log and inputs, and gives the target those by path, with libFuzzer's copy
/// of an input kept beside them, at the commit the run was made for. Nothing
/// outside that directory changes. It runs in bash and, where there is one,
/// zsh.
#[test]
#[allow(clippy::too_many_lines)] // the stubs, then each bundle in each shell
fn p5_test_02_the_reproduction_reads_a_bundle_as_data_alone() {
    // A bundle that `tar` makes of the honest one's files and more, one made
    // by hand, or a text that is no tar archive, given the directory outside
    // the bundle's that its links name.
    enum Made {
        Tree(fn(&Path)),
        Raw(fn() -> Vec<u8>),
        Text(fn(&Path) -> String),
    }
    let command = reproduction();
    // The log's control characters as text, and no preprocessor.
    let log = r#"`cat -v "$dir/artifacts/TARGET.log" | LESSOPEN= less`"#;
    assert!(fuzzing_section().contains(log));
    let gh = r#"echo "gh $*" >> "$LOGS/calls"
if [[ "$1 $2" == "run view" ]]; then echo 0123abcd; exit; fi
while (( $# )); do
  if [[ $1 == -D ]]; then mkdir -p "$2" && cp "$BUNDLE" "$2/fuzz-sql.tar.gz.age" || exit; fi
  shift
done"#;
    let git = r#"echo "git $*" >> "$LOGS/calls""#;
    // A key that decrypts what it is given to itself.
    let age = r#"echo "age $*" >> "$LOGS/calls"
out=/dev/stdout
while (( $# )); do
  case $1 in -o) out=$2; shift ;; -i) shift ;; -*) ;; *) in=$1 ;; esac
  shift
done
cat "$in" > "$out""#;
    let cargo = r#"echo "cargo $* in $(pwd -P)" >> "$LOGS/calls"
for arg; do if [[ -d $arg ]]; then ls -A "$arg" >> "$LOGS/inputs"; fi; done"#;
    let just = r#"[[ $* == "--evaluate fuzz_toolchain" ]] && echo nightly-2026-10-23"#;
    let runner = Runner::new(&[
        ("gh", gh),
        ("git", git),
        ("age", age),
        ("cargo", cargo),
        ("just", just),
    ]);
    let work = runner.env.work_dir();
    let checkout = work.join("checkout");
    for (file, text) in [
        ("fuzz/Cargo.toml", "[package]\n"),
        ("fuzz/fuzz_targets/sql.rs", "// the target\n"),
        ("justfile", "fuzz:\n"),
    ] {
        fs::create_dir_all(checkout.join(file).parent().unwrap()).unwrap();
        fs::write(checkout.join(file), text).unwrap();
    }
    let before = tree(&checkout);
    let mut shells = vec![vec!["bash", "--noprofile", "--norc", "-c"]];
    let zsh = runner.env.command("zsh").args(["-fc", "true"]).output();
    if zsh.is_ok_and(|out| out.status.success()) {
        shells.push(vec!["zsh", "-f", "-c"]);
    }
    // macOS's `tar` is bsdtar, which reads more than tar archives.
    let version = runner.env.command("tar").arg("--version").output().unwrap();
    let bsdtar = String::from_utf8_lossy(&version.stdout).contains("bsdtar");
    let honest = |made: &Path| {
        fs::create_dir_all(made.join("artifacts/sql")).unwrap();
        fs::write(made.join("artifacts/sql.log"), "the log\n").unwrap();
        fs::write(made.join("artifacts/sql/crash-1"), "the input\n").unwrap();
    };
    let bundles: [(&str, Made, Option<&str>); 7] = [
        ("honest", Made::Tree(|_| {}), Some("crash-1\n")),
        (
            "the log alone",
            Made::Tree(|made| fs::remove_file(made.join("artifacts/sql/crash-1")).unwrap()),
            Some(""),
        ),
        (
            "code beside the input",
            Made::Tree(|made| {
                for file in [
                    "build.rs",
                    ".cargo/config.toml",
                    "fuzz_targets/sql.rs",
                    "Cargo.toml",
                ] {
                    fs::create_dir_all(made.join(file).parent().unwrap()).unwrap();
                    fs::write(made.join(file), "// the bundle's code\n").unwrap();
                }
            }),
            Some("crash-1\n"),
        ),
        (
            "a link to a file outside",
            Made::Tree(|made| symlink("/etc/hosts", made.join("artifacts/sql/hosts")).unwrap()),
            None,
        ),
        (
            "a hard link",
            Made::Tree(|made| {
                let input = made.join("artifacts/sql/crash-1");
                fs::hard_link(input, made.join("artifacts/sql/crash-2")).unwrap();
            }),
            None,
        ),
        (
            "a hard link that carries data, which bsdtar lists as a file",
            Made::Raw(pax_hard_link),
            None,
        ),
        (
            "an mtree file whose directory and file are links out",
            Made::Text(mtree),
            None,
        ),
    ];
    let mut run = 0;
    for shell in &shells {
        for (name, how, inputs) in &bundles {
            run += 1;
            let case = work.join(format!("case-{run}"));
            let (made, logs, tmp) = (case.join("made"), case.join("logs"), case.join("tmp"));
            for dir in [&made, &logs, &tmp] {
                fs::create_dir_all(dir).unwrap();
            }
            // A file and a directory outside the bundle's directory, with
            // modes no bundle gives: the commands leave both as they are.
            let outside = case.join("outside");
            fs::create_dir_all(outside.join("dir")).unwrap();
            fs::write(outside.join("dir/crash-9"), "a file outside\n").unwrap();
            fs::write(outside.join("secret"), "the fake secret\n").unwrap();
            for (path, mode) in [("dir", 0o700), ("secret", 0o600)] {
                fs::set_permissions(outside.join(path), fs::Permissions::from_mode(mode)).unwrap();
            }
            let kept = with_modes(&outside);
            let bundle = case.join("bundle");
            match how {
                Made::Tree(change) => {
                    honest(&made);
                    change(&made);
                    let members: Vec<_> = fs::read_dir(&made)
                        .unwrap()
                        .map(|entry| entry.unwrap().file_name())
                        .collect();
                    let tar = runner
                        .env
                        .command("tar")
                        .arg("-czf")
                        .arg(&bundle)
                        .arg("-C")
                        .arg(&made)
                        .args(&members)
                        .output()
                        .unwrap();
                    assert!(tar.status.success(), "{tar:?}");
                }
                Made::Raw(bytes) => {
                    let raw = case.join("bundle.tar");
                    fs::write(&raw, bytes()).unwrap();
                    let mut gzip = runner.env.command("gzip");
                    let gzip = gzip.arg("-nc").arg(&raw).output().unwrap();
                    assert!(gzip.status.success(), "{gzip:?}");
                    fs::write(&bundle, gzip.stdout).unwrap();
                }
                Made::Text(text) => fs::write(&bundle, text(&outside)).unwrap(),
            }
            let out = runner
                .env
                .command(shell[0])
                .args(&shell[1..])
                .arg(&command)
                .current_dir(&checkout)
                .envs(&runner.vars)
                .env("BUNDLE", &bundle)
                .env("LOGS", &logs)
                .env("TMPDIR", &tmp)
                .output()
                .unwrap();
            let what = format!("{}, {name}: {out:?}", shell[0]);
            assert_eq!(tree(&checkout), before, "{what}");
            assert_eq!(with_modes(&outside), kept, "{what}: a file outside changed");
            let opened = tree(&tmp);
            for (path, entry) in &opened {
                assert!(!entry.starts_with("-> "), "{what}: {path:?}");
                assert!(
                    path.components()
                        .nth(1)
                        .is_some_and(|c| c.as_os_str() == "artifacts")
                        || path.components().count() <= 2,
                    "{what}: {path:?} taken from the bundle"
                );
            }
            let calls = fs::read_to_string(logs.join("calls")).unwrap();
            let cargo = calls.lines().find(|line| line.starts_with("cargo "));
            let Some(inputs) = inputs else {
                assert!(!out.status.success(), "{what}");
                assert_eq!(cargo, None, "{what}");
                assert!(
                    !opened.keys().any(|path| path.ends_with("artifacts")),
                    "{what}: nothing is extracted"
                );
                // The listing check printed what it refuses, wherever `tar`
                // can read the bundle; GNU tar stops at an mtree one.
                let listed = String::from_utf8_lossy(&out.stdout);
                if bsdtar || !matches!(how, Made::Text(_)) {
                    assert!(!listed.is_empty(), "{what}: refused at the listing");
                }
                if bsdtar && matches!(how, Made::Text(_)) {
                    for (member, target) in [("sql", "dir"), ("sql.log", "secret")] {
                        let target = outside.join(target);
                        let line = format!("./artifacts/{member} -> {}", target.display());
                        assert!(listed.contains(&line), "{what}: {line}");
                    }
                }
                continue;
            };
            assert!(out.status.success(), "{what}");
            // The run's commit first, then the target on the inputs, by path.
            let checks_out = calls
                .lines()
                .position(|line| line.starts_with("git checkout ") && line.contains("0123abcd"))
                .unwrap_or_else(|| panic!("{what}: no checkout of the run's commit: {calls}"));
            let runs = calls.lines().position(|line| line.starts_with("cargo "));
            assert!(
                runs.is_some_and(|runs| checks_out < runs),
                "{what}: {calls}"
            );
            let cargo = cargo.unwrap();
            let dir = cargo
                .strip_prefix("cargo +nightly-2026-10-23 fuzz run sql ")
                .and_then(|rest| rest.split(' ').next())
                .unwrap_or_else(|| panic!("{what}: {cargo}"));
            let dir = Path::new(dir);
            assert!(
                dir.starts_with(&tmp) && dir.ends_with("artifacts/sql"),
                "{cargo}"
            );
            // libFuzzer's copy of an input that fails goes with the bundle.
            let unpacked = dir.parent().and_then(Path::parent).unwrap();
            let prefix = format!(" -artifact_prefix={}/ in ", unpacked.display());
            assert!(
                cargo.contains(&format!(" -- -runs=0 -timeout=30{prefix}")),
                "{cargo}"
            );
            let fuzz = fs::canonicalize(checkout.join("fuzz")).unwrap();
            assert!(
                cargo.ends_with(&format!(" in {}", fuzz.display())),
                "{cargo}"
            );
            assert_eq!(fs::read_to_string(logs.join("inputs")).unwrap(), *inputs);
            let log = dir.parent().unwrap().join("sql.log");
            assert_eq!(fs::read_to_string(log).unwrap(), "the log\n");
        }
    }
}

/// The steps of the job `id`, each without the blank lines after it.
fn steps<'a>(workflow: &'a str, id: &str) -> Vec<Vec<&'a str>> {
    let mut steps: Vec<Vec<&str>> = Vec::new();
    let lines = job(workflow, id);
    for line in lines
        .iter()
        .skip_while(|line| line.trim() != "steps:")
        .skip(1)
    {
        if line.starts_with("      - ") {
            steps.push(Vec::new());
        }
        if let Some(step) = steps.last_mut() {
            step.push(line);
        }
    }
    for step in &mut steps {
        while step.last().is_some_and(|line| line.is_empty()) {
            step.pop();
        }
    }
    steps
}

/// The lines of the fuzzing jobs that name what fuzz/artifacts/ holds or the
/// job's summary: the encryption's. The fuzzing step's shell, fuzz-step.sh,
/// writes the log there.
const FINDINGS: [&str; 2] = [
    r#"echo "FUZZ_AGE_RECIPIENT is not set, so the input and the log of $TARGET are not kept." | tee -a "$GITHUB_STEP_SUMMARY""#,
    r#"tar -czf - -C fuzz artifacts | age -r "$RECIPIENT" -o "$RUNNER_TEMP/fuzz-$TARGET.tar.gz.age""#,
];

/// The job's summary is as public as its log. No step of the fuzzing jobs
/// but the encryption reads what the fuzzing found or writes the summary: by
/// name, and by what the steps after the fuzzing print once a target has
/// failed. A plain copy of the findings is refused too, though no step
/// uploads it: a later step, or an action's post step, could.
#[test]
fn p5_test_02_no_other_step_reads_the_findings_or_writes_the_summary() {
    for (file, id) in [(NIGHTLY, "fuzz"), (CI, "fuzz-smoke")] {
        let workflow = read(file);
        for line in job(&workflow, id) {
            let line = line.trim();
            if !line.starts_with('#')
                && (line.contains("artifacts") || line.contains("GITHUB_STEP_SUMMARY"))
            {
                assert!(FINDINGS.contains(&line), "{file}: {line}");
            }
        }
        let steps = steps(&workflow, id);
        let fuzzing = steps
            .iter()
            .position(|step| step.contains(&"        shell: bash scripts/fuzz-step.sh {0}"))
            .unwrap();
        for recipient in ["age1test", ""] {
            let mut runner = Runner::new(&[("just", JUST), ("age", AGE)]);
            for (name, value) in [
                ("FOUND", "crash-da39"),
                ("STATUS", "1"),
                ("RECIPIENT", recipient),
                ("KIND", "crash"),
                ("KEPT", "true"),
            ] {
                runner.vars.insert(name, value.to_owned());
            }
            let mut shown = String::new();
            for step in &steps[fuzzing..] {
                if step.iter().any(|line| line.starts_with("        run: ")) {
                    let out = runner.run(step);
                    shown.push_str(&String::from_utf8_lossy(&out.stdout));
                    shown.push_str(&String::from_utf8_lossy(&out.stderr));
                }
            }
            assert!(runner.read("fuzz/artifacts/sql.log").contains("SECRET"));
            for (what, text) in [
                ("log", shown),
                ("summary", runner.read("summary")),
                ("outputs", runner.read("output")),
            ] {
                assert!(
                    !text.contains("SECRET"),
                    "{file}, {recipient:?}: {what}: {text}"
                );
            }
        }
    }
}

/// Each `uses:` step of the job `id`: its action, without the version, and
/// the lines of every `path:` it is given. It reads the block style the
/// workflows are written in, and fails on what it cannot read: a step in flow
/// style, or a line holding the word `uses`, or in a `uses:` step the word
/// `path`, that is not a key it read.
fn uses<'a>(workflow: &'a str, id: &str) -> Vec<(&'a str, Vec<&'a str>)> {
    let mut found = Vec::new();
    for step in steps(workflow, id) {
        let keys: Vec<&str> = step
            .iter()
            .map(|line| {
                let line = line.trim_start();
                line.strip_prefix("- ").unwrap_or(line)
            })
            .collect();
        assert!(
            !keys[0].trim_start().starts_with('{'),
            "a step in flow style: {step:#?}"
        );
        let mut read = vec![false; step.len()];
        let mut action = None;
        for (at, key) in keys.iter().enumerate() {
            if let Some(name) = key.strip_prefix("uses: ") {
                assert!(action.is_none(), "two actions in one step: {step:#?}");
                action = name.split('@').next();
                read[at] = true;
            }
        }
        let mut paths = Vec::new();
        for (at, key) in keys.iter().enumerate() {
            let Some(path) = key.strip_prefix("path:").filter(|_| action.is_some()) else {
                continue;
            };
            read[at] = true;
            let path = path.trim();
            if !path.starts_with(['|', '>']) {
                paths.push(path);
                continue;
            }
            let indent = step[at].len() - step[at].trim_start().len();
            for (below, line) in step.iter().enumerate().skip(at + 1) {
                if !line.trim().is_empty() && line.len() - line.trim_start().len() <= indent {
                    break;
                }
                read[below] = true;
                if !line.trim().is_empty() {
                    paths.push(line.trim());
                }
            }
        }
        for (line, read) in step.iter().zip(&read) {
            let unread = holds_word(line, "uses") || action.is_some() && holds_word(line, "path");
            assert!(
                *read || !unread,
                "a line the pin cannot read: {line:?} in {step:#?}"
            );
        }
        if let Some(action) = action {
            found.push((action, paths));
        }
    }
    found
}

/// Whether `line` holds `word` as a word of its own: `uses` in `"uses":` or
/// `uses:` and a tab, not in `refuses`.
fn holds_word(line: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    line.match_indices(word)
        .any(|(at, _)| !line[..at].ends_with(part) && !line[at + word.len()..].starts_with(part))
}

/// A `uses:` step can keep fuzz/ where every pull request's run can read it:
/// a cache of the whole directory, for one. The tests that run the steps run
/// only the `run:` ones, so each fuzzing job's actions, and the paths they
/// are given, are the ones below: a new one fails this test, and a reviewer
/// looks at what it keeps. So does a step `uses` cannot read.
#[test]
fn p5_test_02_the_fuzzing_jobs_use_no_other_action_or_path() {
    let corpus = "fuzz/corpus/${{ matrix.target }}";
    let bundle = "${{ runner.temp }}/fuzz-${{ matrix.target }}.tar.gz.age";
    assert_eq!(
        uses(&read(NIGHTLY), "fuzz"),
        [
            ("actions/checkout", vec![]),
            ("taiki-e/install-action", vec![]),
            ("Swatinem/rust-cache", vec![]),
            ("actions/cache/restore", vec![corpus]),
            ("actions/cache/save", vec![corpus]),
            ("actions/upload-artifact", vec![bundle]),
        ]
    );
    assert_eq!(
        uses(&read(CI), "fuzz-smoke"),
        [
            ("actions/checkout", vec![]),
            ("taiki-e/install-action", vec![]),
            ("Swatinem/rust-cache", vec![]),
            ("actions/cache/restore", vec![corpus]),
            ("actions/upload-artifact", vec![bundle]),
        ]
    );
}
