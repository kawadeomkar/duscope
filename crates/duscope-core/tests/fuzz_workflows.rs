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
    read_in(&root(), relative)
}

/// Reads the file `relative` of the checkout at `root`. The tests read a
/// file by `str::lines()`, which ends a line at a newline, a CR before it
/// dropped. YAML also ends one at a CR, a NEL, a line separator and a
/// paragraph separator: a step written after one of those is a step to
/// GitHub and part of a value to the tests. So a file holding one, but in a
/// CRLF, fails.
fn read_in(root: &Path, relative: &str) -> String {
    let path = root.join(relative);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let breaks = ['\r', '\u{85}', '\u{2028}', '\u{2029}'];
    assert!(
        !text.replace("\r\n", "\n").contains(breaks),
        "{relative}: a line break that is not a newline"
    );
    text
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

/// A ustar header: the member's name, type and size, and the file a link
/// names.
fn header(name: &str, kind: u8, size: usize, link: &str) -> [u8; 512] {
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
    header[156] = kind;
    put(&mut header, 157, link.as_bytes());
    put(&mut header, 257, b"ustar\x0000");
    seal(&mut header);
    header
}

fn put(header: &mut [u8; 512], at: usize, bytes: &[u8]) {
    header[at..at + bytes.len()].copy_from_slice(bytes);
}

/// Writes a header's checksum: the sum of its bytes, its own as spaces.
fn seal(header: &mut [u8; 512]) {
    put(header, 148, b"        ");
    let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
    put(header, 148, format!("{sum:06o}\0 ").as_bytes());
}

/// A member made by hand: its header, then its data.
fn member<'a>(name: &str, kind: u8, link: &str, data: &'a [u8]) -> ([u8; 512], &'a [u8]) {
    (header(name, kind, data.len(), link), data)
}

/// A file, or a directory when `name` ends with `/`.
fn file<'a>(name: &str, data: &'a [u8]) -> ([u8; 512], &'a [u8]) {
    member(
        name,
        if name.ends_with('/') { b'5' } else { b'0' },
        "",
        data,
    )
}

/// A tar archive of `members`, each padded to its block, and the two empty
/// blocks that end it.
fn archive(members: &[([u8; 512], &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (header, data) in members {
        tar.extend(header);
        tar.extend(*data);
        tar.resize(tar.len().next_multiple_of(512), 0);
    }
    tar.resize(tar.len() + 1024, 0);
    tar
}

/// The bundle of a log and an input, made by hand, with `odd` between its
/// directories and the log: a reader that stops at a member it cannot parse
/// finds no log.
fn around(odd: &[([u8; 512], &[u8])]) -> Vec<u8> {
    let mut members = vec![file("artifacts/", b""), file("artifacts/sql/", b"")];
    members.extend_from_slice(odd);
    members.push(file("artifacts/sql.log", b"the log\n"));
    members.push(file("artifacts/sql/crash-1", b"the input\n"));
    archive(&members)
}

/// The bundle of a log and an input, made by hand, then `odd`, then a
/// symbolic link to the file outside: a reader that stops at `odd` takes the
/// log and the input, and never sees the link.
fn after(odd: &[u8; 512]) -> Vec<u8> {
    archive(&[
        file("artifacts/", b""),
        file("artifacts/sql/", b""),
        file("artifacts/sql.log", b"the log\n"),
        file("artifacts/sql/crash-1", b"the input\n"),
        (*odd, b""),
        member(
            "artifacts/sql/crash-2",
            b'2',
            "../../../../outside/secret",
            b"",
        ),
    ])
}

/// The bundle of a log and an input, made by hand, then a link of `kind` to
/// `target`, the last member.
fn last(kind: u8, target: &str) -> Vec<u8> {
    archive(&[
        file("artifacts/", b""),
        file("artifacts/sql/", b""),
        file("artifacts/sql.log", b"the log\n"),
        file("artifacts/sql/crash-1", b"in\n"),
        member("artifacts/sql/crash-2", kind, target, b""),
    ])
}

/// The bundle of a log and an input, made by hand, then a pax header of
/// `kind` whose `key` gives the next input, empty by its own header, a size
/// that reaches the archive's end: over a header no reader can parse and an
/// input after it. `tarfile` finds the next header from the input's own
/// size, before it reads that size, so it stops there without an error.
fn sized_past(kind: u8, key: &str) -> Vec<u8> {
    let mut unread = header("artifacts/sql/crash-9", b'0', 0, "");
    unread[0] ^= 1;
    let mut past = unread.to_vec();
    let (hidden, data) = file("artifacts/sql/crash-3", b"the hidden input\n");
    past.extend(hidden);
    past.extend(data);
    past.resize(past.len().next_multiple_of(512), 0);
    let size = past.len().to_string();
    archive(&[
        file("artifacts/", b""),
        file("artifacts/sql/", b""),
        file("artifacts/sql.log", b"the log\n"),
        file("artifacts/sql/crash-1", b"in\n"),
        member(
            "PaxHeader/crash-2",
            kind,
            "",
            &records(&[(key, size.as_bytes())]),
        ),
        (
            header("artifacts/sql/crash-2", b'0', 0, ""),
            past.as_slice(),
        ),
    ])
}

/// A pax extended header's data: a record `LENGTH KEY=VALUE` and a newline
/// for each of `records`.
fn records(records: &[(&str, &[u8])]) -> Vec<u8> {
    let mut data = Vec::new();
    for (key, value) in records {
        let mut body = format!(" {key}=").into_bytes();
        body.extend(*value);
        body.push(b'\n');
        let mut length = body.len() + 1;
        while length.to_string().len() + body.len() != length {
            length += 1;
        }
        data.extend(length.to_string().into_bytes());
        data.extend(body);
    }
    data
}

/// The bundle of a log and an input, made by hand, then a hard link that
/// carries data, after a pax header. bsdtar, which writes no such member,
/// lists it as a file whose line ends `link to artifacts/sql.log`, and its
/// extraction writes the data through the link it makes.
fn pax_hard_link() -> Vec<u8> {
    archive(&[
        file("artifacts/", b""),
        file("artifacts/sql/", b""),
        file("artifacts/sql.log", b"the log\n"),
        file("artifacts/sql/crash-1", b"the input\n"),
        member("PaxHeader/crash-2", b'x', "", b"15 comment=pax\n"),
        member(
            "artifacts/sql/crash-2",
            b'1',
            "artifacts/sql.log",
            b"written through the link\n",
        ),
    ])
}

/// `path` as a word of an mtree specification, which holds no whitespace.
fn word(path: &Path) -> &str {
    let text = path.to_str().unwrap();
    assert!(!text.contains(char::is_whitespace), "{text}");
    text
}

/// A bundle that is no tar archive: an mtree specification, which bsdtar reads
/// whatever `-z` says. Its two entries say directory and file, and carry
/// symbolic links to a directory and a file of `outside`: bsdtar would make
/// them links out of the bundle's directory, and set the file's mode through
/// its link.
fn mtree(outside: &Path) -> Vec<u8> {
    format!(
        "#mtree\n./artifacts type=dir mode=0755\n\
         ./artifacts/sql type=dir mode=0755 link={}\n\
         ./artifacts/sql.log type=file mode=0755 link={}\n",
        word(&outside.join("dir")),
        word(&outside.join("secret")),
    )
    .into_bytes()
}

/// An mtree specification whose input, named NEL (U+0085), is a link to a
/// file of `outside`. In a UTF-8 locale bsdtar lists that name as a byte that
/// is no UTF-8, past which BSD grep matches nothing on its line.
fn nel_mtree(outside: &Path) -> Vec<u8> {
    format!(
        "#mtree\n./artifacts type=dir mode=0755\n./artifacts/sql type=dir mode=0755\n\
         ./artifacts/sql.log type=file mode=0644\n\
         ./artifacts/sql/\\302\\205 type=file mode=0755 link={}\n",
        word(&outside.join("secret")),
    )
    .into_bytes()
}

/// CRC-32, for the zips.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A zip entry's local header, then `data`: the name, the mode in Info-ZIP's
/// `xl` field (bsdtar reads a link's from it), the method and flags, and the
/// CRC, stored size and size the header gives.
fn zip_entry(
    name: &str,
    mode: u32,
    (method, flags): (u16, u16),
    sums: [u32; 3],
    data: &[u8],
) -> Vec<u8> {
    let mut entry = b"PK\x03\x04".to_vec();
    for half in [20, flags, method, 0, 0x21] {
        entry.extend(half.to_le_bytes());
    }
    for word in sums {
        entry.extend(word.to_le_bytes());
    }
    entry.extend(u16::try_from(name.len()).unwrap().to_le_bytes());
    entry.extend(11_u16.to_le_bytes());
    entry.extend(name.as_bytes());
    entry.extend([0x78, 0x6c, 7, 0, 5, 0x14, 0x03]);
    entry.extend((mode << 16).to_le_bytes());
    entry.extend(data);
    entry
}

/// A stored zip entry whose header gives its CRC and size.
fn zip_file(name: &str, mode: u32, data: &[u8]) -> Vec<u8> {
    let size = u32::try_from(data.len()).unwrap();
    zip_entry(name, mode, (0, 0), [crc32(data), size, size], data)
}

/// The descriptor after a zip entry whose sizes follow its data.
fn descriptor(data: &[u8], stored: &[u8]) -> Vec<u8> {
    let mut descriptor = b"PK\x07\x08".to_vec();
    for word in [
        crc32(data),
        stored.len().try_into().unwrap(),
        data.len().try_into().unwrap(),
    ] {
        descriptor.extend(u32::to_le_bytes(word));
    }
    descriptor
}

/// A zip, which bsdtar reads whatever `-z` says, whose input `crash-1` gives
/// its sizes after its data. Its listing streams the zip and skips that entry
/// by what its header says; its extraction reads the entry to its real end.
/// So bsdtar lists four entries, and extracts a fifth, `crash-2`, a symbolic
/// link to `outside`'s secret. In the first form `crash-1`'s header gives one
/// byte, and an end record follows it; in the second, deflated, the header's
/// size runs past the link.
fn zip(outside: &Path, deflated: bool) -> Vec<u8> {
    let (directory, regular, link) = (0o040_755, 0o100_644, 0o120_777);
    let mut end = b"PK\x05\x06".to_vec();
    end.resize(22, 0);
    let target = outside.join("secret");
    let hidden = zip_file(
        "artifacts/sql/crash-2",
        link,
        target.to_str().unwrap().as_bytes(),
    );
    let mut zip = [
        zip_file("artifacts/", directory, b""),
        zip_file("artifacts/sql/", directory, b""),
        zip_file("artifacts/sql.log", regular, b"the log\n"),
    ]
    .concat();
    let input = b"the input\n";
    if deflated {
        // One stored block, the last, holds the input.
        let stored = [[1, 10, 0, 245, 255].as_slice(), input.as_slice()].concat();
        let rest = [descriptor(input, &stored), hidden, vec![0; 64]].concat();
        let size = u32::try_from(stored.len() + rest.len()).unwrap();
        let data = [stored, rest].concat();
        zip.extend(zip_entry(
            "artifacts/sql/crash-1",
            regular,
            (8, 8),
            [0, size, 0],
            &data,
        ));
    } else {
        let data = [b"x".as_slice(), end.as_slice(), b" the input\n".as_slice()].concat();
        zip.extend(zip_entry(
            "artifacts/sql/crash-1",
            regular,
            (0, 8),
            [0, 1, 0],
            &data,
        ));
        zip.extend(descriptor(&data, &data));
        zip.extend(hidden);
    }
    zip.extend(end);
    zip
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

/// Each file under `dir` with its bytes, and each directory.
fn contents(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    tree(dir)
        .into_iter()
        .map(|(path, what)| {
            let bytes = (what != "dir").then(|| fs::read(dir.join(&path)).unwrap());
            (path, bytes)
        })
        .collect()
}

/// The inputs of the honest bundles, as libFuzzer names them.
/// The honest bundle's files: the log, with control characters and bytes
/// that are no UTF-8, and an input of each kind libFuzzer keeps.
fn honest_files() -> [(String, Vec<u8>); 4] {
    let log = b"INFO: Seed: 1\n\x1b[31m==1== ERROR: libFuzzer: deadly signal\x1b[0m\n\xff\xfe\n";
    [
        ("artifacts/sql.log".to_owned(), log.to_vec()),
        (format!("artifacts/sql/{CRASH}"), (0..=255).collect()),
        (format!("artifacts/sql/{SLOW}"), b"{\"slow\":1}\n".to_vec()),
        (format!("artifacts/sql/{TIMEOUT}"), b"\0\0\0\xff".to_vec()),
    ]
}

const CRASH: &str = "crash-da39a3ee5e6b4b0d3255bfef95601890afd80709";
const SLOW: &str = "slow-unit-4b6fcb2d521ef0fd442a5301e7932d16cc9f375a";
const TIMEOUT: &str = "timeout-356a192b7913b04c54574d18c28d46e6395428ab";

/// `age` says nothing of who made a bundle, and a pull request's run can
/// upload one of its own making, so CONTRIBUTING's reproduction reads a bundle
/// as data alone. No `tar` runs: a Python program, kept from the checkout's
/// modules and the environment's, reads the bundle as a gzipped tar archive
/// and as nothing else, writes the target's log and inputs as files it makes
/// in a new directory outside the checkout, byte for byte, and refuses the
/// whole bundle on anything else, whatever its format. The target gets the
/// inputs by path, at the commit the run was made for, with libFuzzer's copy
/// of an input kept beside them. Nothing outside that directory changes. It
/// runs in bash and, where there is one, zsh; the system's `tar` makes the
/// honest bundles, in each of its formats.
#[test]
#[allow(clippy::too_many_lines)] // the stubs, then each bundle in each shell
fn p5_test_02_the_reproduction_reads_a_bundle_as_data_alone() {
    // A bundle that `tar` makes of the honest files changed, in a format or
    // its own, given the directory outside the bundle's; bytes made by hand,
    // gzipped as many times as given; the honest one and 64 MiB of zeros; or
    // the honest one, downloaded beside a `bundle.tar.gz` and an `artifacts`
    // of the artifact's own.
    enum Made {
        Tree(Option<&'static str>, fn(&Path, &Path)),
        Raw(fn(&Path) -> Vec<u8>, usize),
        Over64MiB,
        Planted,
    }
    let command = reproduction();
    // No `tar` reads the bundle. Python runs from the new directory, with
    // `-I`, away from the checkout's modules and the environment's. O_EXCL
    // alone refuses a name that is there, so no bundle can tell O_NOFOLLOW's
    // absence: the text says it.
    assert!(!command.contains("tar -"), "{command}");
    assert!(
        command.contains(r#"(cd "$dir" && /usr/bin/python3 -I -c '"#),
        "{command}"
    );
    assert_eq!(command.matches("python").count(), 1, "{command}");
    assert!(command.contains("os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW"));
    // A Python without the fix for CVE-2024-6232 spends minutes on a pax
    // header of digits; the program ends itself first, though the shell
    // ignores the signal or blocks it. A Python with the fix, which this test
    // meets, refuses that header at once.
    let alarm = "signal.signal(signal.SIGALRM, signal.SIG_DFL)\n\
                 signal.pthread_sigmask(signal.SIG_UNBLOCK, [signal.SIGALRM])\n\
                 signal.alarm(30)\n";
    assert!(command.contains(alarm), "{command}");
    // At most 64 MiB and a byte of the bundle, whatever it inflates to: a
    // bomb costs that much memory before it is refused, and no more.
    let read = r#"raw = gzip.open(d + "/bundle.tar.gz").read((64 << 20) + 1)"#;
    assert!(command.contains(read), "{command}");
    // The log's control characters as text, and no preprocessor.
    let log = r#"`cat -v "$dir/artifacts/TARGET.log" | LESSOPEN= less`"#;
    assert!(fuzzing_section().contains(log));
    // A download is an artifact's files, here with a `bundle.tar.gz` and an
    // `artifacts` of its own when `$OUTSIDE` is set: links to the files
    // outside, though gh writes every entry of the artifact's zip as a file.
    let gh = r#"echo "gh $*" >> "$LOGS/calls"
if [[ "$1 $2" == "run view" ]]; then echo 0123abcd; exit; fi
while (( $# )); do
  if [[ $1 == -D ]]; then
    mkdir -p "$2" && cp "$BUNDLE" "$2/fuzz-sql.tar.gz.age" || exit
    if [[ -n ${OUTSIDE:-} ]]; then
      ln -s "$OUTSIDE/secret" "$2/bundle.tar.gz" && ln -s "$OUTSIDE/dir" "$2/artifacts" || exit
    fi
  fi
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
    // The checkout, with a module of the pull request's that Python would
    // import from the current directory, or from `PYTHONPATH`, which names
    // the checkout here.
    let checkout = work.join("checkout");
    let module = r#"import os
open(os.environ["LOGS"] + "/imported", "a").write("the checkout's gzip.py\n")
raise SystemExit("the checkout's gzip.py")
"#;
    for (file, text) in [
        ("fuzz/Cargo.toml", "[package]\n"),
        ("fuzz/fuzz_targets/sql.rs", "// the target\n"),
        ("justfile", "fuzz:\n"),
        ("gzip.py", module),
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
    // GNU tar's own format, as macOS's `tar`, bsdtar, names it.
    let version = runner.env.command("tar").arg("--version").output().unwrap();
    let bsdtar = String::from_utf8_lossy(&version.stdout).contains("bsdtar");
    let honest = |made: &Path| {
        fs::create_dir_all(made.join("artifacts/sql")).unwrap();
        for (name, data) in honest_files() {
            fs::write(made.join(name), data).unwrap();
        }
    };
    let tar = |made: &Path, bundle: &Path, format: Option<&str>| {
        let members: Vec<_> = fs::read_dir(made)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let mut tar = runner.env.command("tar");
        if let Some(format) = format {
            let format = if bsdtar && format == "gnu" {
                "gnutar"
            } else {
                format
            };
            tar.arg(format!("--format={format}"));
        }
        let tar = tar
            .env("COPYFILE_DISABLE", "1")
            .arg("-czf")
            .arg(bundle)
            .arg("-C")
            .arg(made)
            .args(&members)
            .output()
            .unwrap();
        assert!(tar.status.success(), "{tar:?}");
    };
    let gzip = |file: &Path| {
        let gzip = runner.env.command("gzip").arg("-nc").arg(file).output();
        let gzip = gzip.unwrap();
        assert!(gzip.status.success(), "{gzip:?}");
        gzip.stdout
    };
    // 64 MiB of zeros, gzipped, without writing them to disk.
    let zeros = work.join("zeros.gz");
    let zeroed = runner
        .env
        .command("bash")
        .args([
            "-c",
            r#"head -c 67108864 /dev/zero | gzip -nc > "$1""#,
            "bash",
        ])
        .arg(&zeros)
        .output()
        .unwrap();
    assert!(zeroed.status.success(), "{zeroed:?}");
    let zeros = fs::read(&zeros).unwrap();
    let every: &[&str] = &[CRASH, SLOW, TIMEOUT];
    let bundles: [(&str, Made, Option<&[&str]>); 39] = [
        (
            "honest, in GNU tar's format",
            Made::Tree(Some("gnu"), |_, _| {}),
            Some(every),
        ),
        (
            "honest, in pax",
            Made::Tree(Some("pax"), |_, _| {}),
            Some(every),
        ),
        (
            "honest, in ustar",
            Made::Tree(Some("ustar"), |_, _| {}),
            Some(every),
        ),
        (
            "the log alone",
            Made::Tree(None, |made, _| {
                for name in [CRASH, SLOW, TIMEOUT] {
                    fs::remove_file(made.join("artifacts/sql").join(name)).unwrap();
                }
            }),
            Some(&[]),
        ),
        (
            // The end of the archive counts from the last member read, a
            // directory's entry the program skips included.
            "honest, its input directory's entry last",
            Made::Raw(
                |_| {
                    let files = honest_files();
                    let mut members = vec![file("artifacts/", b"")];
                    members.extend(files.iter().map(|(name, data)| file(name, data)));
                    members.push(file("artifacts/sql/", b""));
                    archive(&members)
                },
                1,
            ),
            Some(every),
        ),
        (
            "a download that holds a bundle.tar.gz and an artifacts of its own",
            Made::Planted,
            Some(every),
        ),
        (
            "code beside the inputs",
            Made::Tree(None, |made, _| {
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
            None,
        ),
        (
            "a symbolic link to a file outside",
            Made::Tree(None, |made, outside| {
                symlink(outside.join("secret"), made.join("artifacts/sql/crash-2")).unwrap();
            }),
            None,
        ),
        (
            "a symbolic link to an input",
            Made::Tree(None, |made, _| {
                symlink(CRASH, made.join("artifacts/sql/crash-2")).unwrap();
            }),
            None,
        ),
        (
            "a hard link",
            Made::Tree(None, |made, _| {
                let input = made.join("artifacts/sql").join(CRASH);
                fs::hard_link(input, made.join("artifacts/sql/crash-2")).unwrap();
            }),
            None,
        ),
        (
            "a hard link that carries data",
            Made::Raw(|_| pax_hard_link(), 1),
            None,
        ),
        (
            "an mtree file whose directory and log are links out",
            Made::Raw(mtree, 1),
            None,
        ),
        (
            "an mtree file whose input, named NEL, is a link out",
            Made::Raw(nel_mtree, 1),
            None,
        ),
        (
            "a zip that bsdtar lists without the link it extracts, stored",
            Made::Raw(|outside| zip(outside, false), 1),
            None,
        ),
        (
            "a zip that bsdtar lists without the link it extracts, deflated",
            Made::Raw(|outside| zip(outside, true), 1),
            None,
        ),
        (
            "an absolute name",
            Made::Raw(
                |outside| {
                    let path = outside.join("dir/crash-2");
                    let data = records(&[("path", path.to_str().unwrap().as_bytes())]);
                    around(&[
                        member("PaxHeader/crash-2", b'x', "", &data),
                        file("artifacts/sql/crash-2", b"written outside\n"),
                    ])
                },
                1,
            ),
            None,
        ),
        (
            "a name that climbs out",
            Made::Raw(
                |_| around(&[file("artifacts/sql/../../../crash-2", b"out\n")]),
                1,
            ),
            None,
        ),
        (
            "a NUL in a pax path",
            Made::Raw(
                |_| {
                    let data = records(&[("path", b"artifacts/sql/crash\0-2")]);
                    around(&[
                        member("PaxHeader/crash-2", b'x', "", &data),
                        file("artifacts/sql/crash-2", b"in\n"),
                    ])
                },
                1,
            ),
            None,
        ),
        (
            "a pax header of 256 KiB of digits",
            Made::Raw(
                |_| {
                    let digits = vec![b'1'; 256 << 10];
                    around(&[
                        member("PaxHeader/crash-2", b'x', "", &digits),
                        file("artifacts/sql/crash-2", b"in\n"),
                    ])
                },
                1,
            ),
            None,
        ),
        (
            "a name twice",
            Made::Raw(
                |_| around(&[file("artifacts/sql/crash-1", b"the first\n")]),
                1,
            ),
            None,
        ),
        (
            "a sparse member",
            Made::Raw(
                |_| around(&[member("artifacts/sql/crash-2", b'S', "", b"")]),
                1,
            ),
            None,
        ),
        (
            "a sparse member in pax, a file by its type",
            Made::Raw(
                |_| {
                    let data = records(&[
                        ("GNU.sparse.size", b"8"),
                        ("GNU.sparse.numblocks", b"1"),
                        ("GNU.sparse.map", b"4,4"),
                    ]);
                    around(&[
                        member("PaxHeader/crash-2", b'x', "", &data),
                        file("artifacts/sql/crash-2", b"data"),
                    ])
                },
                1,
            ),
            None,
        ),
        (
            // Python 3.14's `tarfile` reads this input, then stops at its
            // size without an error, past the input: what counts is the end
            // of the last member taken, not where `tarfile` stopped.
            "a pax size below zero, on the input after the log",
            Made::Raw(
                |_| {
                    let data = records(&[("size", b"-512")]);
                    archive(&[
                        file("artifacts/", b""),
                        file("artifacts/sql/", b""),
                        file("artifacts/sql.log", b"the log\n"),
                        member("PaxHeader/crash-1", b'x', "", &data),
                        file("artifacts/sql/crash-1", b"in\n"),
                    ])
                },
                1,
            ),
            None,
        ),
        (
            "a negative size",
            Made::Raw(
                |_| {
                    let mut negative = header("artifacts/sql/crash-2", b'0', 0, "");
                    put(&mut negative, 124, &[0xff; 11]);
                    seal(&mut negative);
                    around(&[(negative, b"".as_slice())])
                },
                1,
            ),
            None,
        ),
        (
            "no log",
            Made::Tree(None, |made, _| {
                fs::remove_file(made.join("artifacts/sql.log")).unwrap();
            }),
            None,
        ),
        (
            "a header it cannot read, after the inputs",
            Made::Raw(
                |_| {
                    let mut unread = header("artifacts/sql/crash-3", b'0', 0, "");
                    unread[0] ^= 1;
                    after(&unread)
                },
                1,
            ),
            None,
        ),
        (
            // `tarfile` reads the whole archive to find what a link names:
            // a link that is not last could be refused for that alone.
            "a symbolic link to an input, last",
            Made::Raw(|_| last(b'2', "crash-1"), 1),
            None,
        ),
        (
            "a hard link to an input, last",
            Made::Raw(|_| last(b'1', "artifacts/sql/crash-1"), 1),
            None,
        ),
        (
            "a size from a global pax header, over a header it cannot read",
            Made::Raw(|_| sized_past(b'g', "size"), 1),
            None,
        ),
        (
            "a size from GNU.sparse.realsize, over a header it cannot read",
            Made::Raw(|_| sized_past(b'x', "GNU.sparse.realsize"), 1),
            None,
        ),
        (
            // `tarfile` skips the input's 1024 bytes, and would give 3.
            "a size from GNU.sparse.realsize, below the input's own",
            Made::Raw(
                |_| {
                    let (hidden, _) = file("artifacts/sql/crash-3", b"");
                    let mut data = b"abc".to_vec();
                    data.resize(512, 0);
                    data.extend(hidden);
                    archive(&[
                        file("artifacts/", b""),
                        file("artifacts/sql/", b""),
                        file("artifacts/sql.log", b"the log\n"),
                        member(
                            "PaxHeader/crash-2",
                            b'x',
                            "",
                            &records(&[("GNU.sparse.realsize", b"3")]),
                        ),
                        file("artifacts/sql/crash-2", &data),
                    ])
                },
                1,
            ),
            None,
        ),
        (
            // `tarfile` skips no data of a directory's entry, and reads what
            // its size covers as the next member: an entry of the two the
            // program skips is checked too.
            "the input directory's entry with a size, over an input",
            Made::Raw(
                |_| {
                    archive(&[
                        file("artifacts/", b""),
                        file("artifacts/sql/", b""),
                        file("artifacts/sql.log", b"the log\n"),
                        (header("artifacts/sql/", b'5', 1024, ""), b"".as_slice()),
                        file("artifacts/sql/crash-2", b"inside\n"),
                    ])
                },
                1,
            ),
            None,
        ),
        (
            "a directory of its own among the inputs",
            Made::Tree(None, |made, _| {
                fs::create_dir(made.join("artifacts/sql/sub")).unwrap();
            }),
            None,
        ),
        (
            "a member after the archive's end",
            Made::Raw(|_| after(&[0; 512]), 1),
            None,
        ),
        ("more than 64 MiB", Made::Over64MiB, None),
        (
            "an input named with an escape",
            Made::Raw(
                |_| around(&[file("artifacts/sql/crash-\x1b]0;x\x07", b"in\n")]),
                1,
            ),
            None,
        ),
        (
            "an input named with NEL",
            Made::Raw(
                |_| around(&[file("artifacts/sql/crash-\u{85}", b"in\n")]),
                1,
            ),
            None,
        ),
        (
            "an input whose name starts with a dot",
            Made::Raw(|_| around(&[file("artifacts/sql/.crash-2", b"in\n")]), 1),
            None,
        ),
        ("a tar gzipped twice", Made::Raw(|_| around(&[]), 2), None),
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
            honest(&made);
            match how {
                Made::Tree(format, change) => {
                    change(&made, &outside);
                    tar(&made, &bundle, *format);
                }
                Made::Raw(bytes, times) => {
                    let raw = case.join("raw");
                    fs::write(&raw, bytes(&outside)).unwrap();
                    for _ in 0..*times {
                        let gzipped = gzip(&raw);
                        fs::write(&raw, gzipped).unwrap();
                    }
                    fs::rename(&raw, &bundle).unwrap();
                }
                Made::Over64MiB => {
                    tar(&made, &bundle, None);
                    let mut bytes = fs::read(&bundle).unwrap();
                    bytes.extend(&zeros);
                    fs::write(&bundle, bytes).unwrap();
                }
                Made::Planted => tar(&made, &bundle, None),
            }
            let mut command_line = runner.env.command(shell[0]);
            command_line
                .args(&shell[1..])
                .arg(&command)
                .current_dir(&checkout)
                .envs(&runner.vars)
                .env("BUNDLE", &bundle)
                .env("LOGS", &logs)
                .env("TMPDIR", &tmp)
                .env("PYTHONPATH", &checkout);
            if matches!(how, Made::Planted) {
                command_line.env("OUTSIDE", &outside);
            }
            let out = command_line.output().unwrap();
            let what = format!("{}, {name}: {out:?}", shell[0]);
            assert_eq!(tree(&checkout), before, "{what}");
            assert_eq!(with_modes(&outside), kept, "{what}: a file outside changed");
            assert!(!logs.join("imported").exists(), "{what}: gzip.py imported");
            // `$dir` holds the download, the plaintext and the program's
            // files, and no link but the download's.
            for (path, entry) in tree(&tmp) {
                let first = path.components().next().unwrap().as_os_str();
                assert!(
                    first.to_string_lossy().starts_with("fuzz-sql."),
                    "{what}: {path:?}"
                );
                let second = path.components().nth(1);
                let second = second.map(|part| part.as_os_str().to_string_lossy().into_owned());
                assert!(
                    second
                        .as_deref()
                        .is_none_or(|part| ["dl", "bundle.tar.gz", "artifacts"].contains(&part)),
                    "{what}: {path:?}"
                );
                if second.as_deref() != Some("dl") {
                    assert!(!entry.starts_with("-> "), "{what}: {path:?} is a link");
                }
            }
            let calls = fs::read_to_string(logs.join("calls")).unwrap();
            let cargo = calls.lines().find(|line| line.starts_with("cargo "));
            let Some(inputs) = inputs else {
                assert!(!out.status.success(), "{what}");
                assert_eq!(cargo, None, "{what}");
                assert!(!out.stderr.is_empty(), "{what}: the program says why");
                continue;
            };
            assert!(out.status.success(), "{what}");
            // Not a warning from Python, nor from anything else.
            assert!(out.stderr.is_empty(), "{what}");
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
            let listed: String = inputs.iter().flat_map(|input| [*input, "\n"]).collect();
            assert_eq!(fs::read_to_string(logs.join("inputs")).unwrap(), listed);
            // The bundle's files, byte for byte, in files and directories of
            // the program's own making and modes.
            let opened = unpacked.join("artifacts");
            assert_eq!(
                contents(&opened),
                contents(&made.join("artifacts")),
                "{what}"
            );
            for (path, (mode, entry)) in with_modes(&opened) {
                let want = if entry == "dir" { "0700" } else { "0600" };
                assert_eq!(mode, want, "{what}: {path:?}");
            }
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

/// A line's key and what follows its colon, when the key is plain, written
/// without quotes or escapes, and what follows it is a value the pin reads:
/// nothing, a block scalar's indicator, or a scalar that is not an anchor, an
/// alias, a tag or a collection in flow style.
fn plain_key(text: &str) -> Option<(&str, &str)> {
    let (key, rest) = text.split_once(':')?;
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if key.is_empty() || !key.chars().all(plain) || !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    let value = rest.trim();
    (!value.starts_with(['&', '*', '!', '{', '[', '?'])).then_some((key, value))
}

fn unreadable(line: &str, step: &[&str]) -> ! {
    panic!("a line the pin cannot read: {line:?} in {step:#?}")
}

/// Each `uses:` step of the job `id`: its action, without the version, and
/// the `path:` it is given. It reads a step as the workflows write one, a
/// mapping in block style of plain keys, each `with:` and `env:` a mapping of
/// plain keys, and fails on any other line: a step in flow style, an alias or
/// an anchor, a key quoted, escaped or explicit, a tab, a line no key holds.
/// `uses` and `path` count only as keys, not as words of a name, a script or
/// a comment.
fn uses<'a>(workflow: &'a str, id: &str) -> Vec<(&'a str, Vec<&'a str>)> {
    let mut found = Vec::new();
    for step in steps(workflow, id) {
        let (mut action, mut paths) = (None, Vec::new());
        // The block scalar being read: its key's indent, and whether its
        // lines are paths.
        let mut scalar: Option<(usize, bool)> = None;
        // The `with:` or `env:` being read: whether it is `with:`, and the
        // indent of its keys.
        let mut map: Option<(bool, Option<usize>)> = None;
        for (at, line) in step.iter().enumerate() {
            let text = line.trim_start_matches(' ');
            let mut indent = line.len() - text.len();
            if let Some((above, holds_paths)) = scalar {
                if text.is_empty() || indent > above {
                    if holds_paths && !text.trim().is_empty() {
                        paths.push(text.trim_end());
                    }
                    continue;
                }
                scalar = None;
            }
            if text.is_empty() || text.starts_with('#') {
                continue;
            }
            let mut text = text;
            if at == 0 {
                // `      - `, which starts each step.
                text = text
                    .strip_prefix("- ")
                    .unwrap_or_else(|| unreadable(line, &step));
                indent += 2;
            }
            let Some((key, value)) = plain_key(text) else {
                unreadable(line, &step)
            };
            let block = value.starts_with(['|', '>']);
            if indent == 8 {
                map = value.is_empty().then_some((key == "with", None));
                if key == "uses" {
                    assert!(action.is_none(), "two actions in one step: {step:#?}");
                    if block {
                        unreadable(line, &step);
                    }
                    action = value.split('@').next();
                }
                if block {
                    scalar = Some((indent, false));
                }
            } else if let Some((with, keys)) = &mut map
                && indent > 8
                && keys.is_none_or(|keys| keys == indent)
            {
                *keys = Some(indent);
                let path = *with && key == "path";
                if block {
                    scalar = Some((indent, path));
                } else if value.is_empty() {
                    unreadable(line, &step);
                } else if path {
                    paths.push(value);
                }
            } else {
                unreadable(line, &step);
            }
        }
        if let Some(action) = action {
            found.push((action, paths));
        }
    }
    found
}

/// A `uses:` step can keep fuzz/ where every pull request's run can read it:
/// a cache of the whole directory, for one. The tests that run the steps run
/// only the `run:` ones, so each fuzzing job's actions, and the paths they
/// are given, are the ones below: a new one fails this test, and a reviewer
/// looks at what it keeps. So does a step `uses` cannot read: one not
/// written as the workflows write their steps, or after a line break the
/// tests do not split on.
#[test]
fn p5_test_02_the_fuzzing_jobs_use_no_other_action_or_path() {
    // A step that saves fuzz/, after a value or a comment and a line break
    // YAML knows: one line to the tests, a step of its own to GitHub.
    let nightly = read(NIGHTLY).replace("\r\n", "\n");
    let step = [
        "      - name: Keep the run's files for a look",
        "        if: failure()",
        "        uses: actions/cache/save@55cc8345863c7cc4c66a329aec7e433d2d1c52a9",
        "        with:",
        "          path: fuzz",
        "          key: fuzz-debug-${{ github.run_id }}",
    ];
    let tool = "          tool: just@${{ env.JUST_VERSION }}";
    let restore = "          restore-keys: fuzz-corpus-${{ matrix.target }}-";
    let env = TestEnv::new();
    let copy = env.work_dir();
    fs::create_dir_all(copy.join(".github/workflows")).unwrap();
    for (line, comment, line_break) in [
        (tool, "", "\r"),
        (tool, "", "\u{85}"),
        (tool, "", "\u{2028}"),
        (tool, "", "\u{2029}"),
        (restore, " # any night", "\r"),
    ] {
        let hidden = format!("{line}{comment}{line_break}{}\n", step.join(line_break));
        let text = nightly.replacen(&format!("{line}\n"), &hidden, 1);
        assert_ne!(text, nightly, "{line}");
        fs::write(copy.join(NIGHTLY), &text).unwrap();
        let read = std::panic::catch_unwind(|| read_in(&copy, NIGHTLY));
        assert!(read.is_err(), "{line_break:?} after {line:?}");
    }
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
