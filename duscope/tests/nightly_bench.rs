//! P0-BENCH-02: the self-hosted benchmark runners and the nightly job.
//!
//! The workflows are read as text, as `ci_workflow.rs` reads ci.yml: jobs are
//! the keys indented by two spaces under `jobs:`, job-level keys by four. The
//! rule that keeps pull requests off the self-hosted machines is checked on
//! every workflow under `.github/workflows/`. The probe, the offline-issue and
//! the publish steps of nightly-bench.yml run for real: the first two against a
//! stand-in for `gh` that answers from files, the last against a throwaway
//! origin repository; the fixture-budget step, against stand-ins for cargo,
//! rustup and caffeinate. They need bash, jq and git on PATH, as the runners
//! have them, and the publish step the Python that `bench/run.sh` picks, under
//! which the unit tests of bench/compare.py run too. The runners' job-started
//! hook, scripts/runners/job-started.sh, runs under bash with the variables a
//! runner gives a job and nothing else. These tests never run the duscope binary.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const NIGHTLY: &str = ".github/workflows/nightly-bench.yml";
const RUNNERS_DOC: &str = "docs/runners.md";

/// The bench labels and the job that runs on each.
const BENCH_JOBS: &[(&str, &str)] = &[("bench-macos", "macos"), ("bench-linux", "linux")];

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

/// Every workflow file, by file name.
fn workflows() -> Vec<(String, String)> {
    let dir = root().join(".github/workflows");
    let mut files: Vec<(String, String)> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"))
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (name, fs::read_to_string(&p).unwrap())
        })
        .collect();
    files.sort();
    files
}

struct Job {
    id: String,
    lines: Vec<String>,
}

impl Job {
    /// The value of a job-level key (`    key: value`), if the job sets it.
    fn key(&self, key: &str) -> Option<&str> {
        let prefix = format!("    {key}:");
        self.lines
            .iter()
            .find_map(|line| line.strip_prefix(&prefix))
            .map(str::trim)
    }

    /// The entries of a job-level block (`    key:` and the deeper lines below
    /// it), comments dropped and list dashes removed.
    fn block(&self, key: &str) -> Vec<&str> {
        let head = format!("    {key}:");
        self.lines
            .iter()
            .skip_while(|line| line.trim_end() != head)
            .skip(1)
            .take_while(|line| line.starts_with("      ") || line.trim().is_empty())
            .map(|line| line.trim().trim_start_matches("- "))
            .filter(|entry| !entry.is_empty() && !entry.starts_with('#'))
            .collect()
    }

    /// Where the job runs: its `runs-on` value or block, and when that is an
    /// expression, its `strategy` block too, which holds the values.
    fn runs_on(&self) -> String {
        let mut target = match self.key("runs-on") {
            Some("") | None => self.block("runs-on").join(" "),
            Some(value) => value.to_owned(),
        };
        if target.contains("${{") {
            target.push(' ');
            target.push_str(&self.block("strategy").join(" "));
        }
        target
    }

    fn self_hosted(&self) -> bool {
        let target = self.runs_on();
        target.contains("self-hosted") || target.contains("bench-")
    }

    /// The `run: |` script of the step with this name, dedented.
    fn step_script(&self, name: &str) -> String {
        let mut lines = self
            .lines
            .iter()
            .skip_while(|line| line.trim() != format!("- name: {name}"))
            .skip(1);
        let run = lines
            .by_ref()
            .find(|line| line.trim() == "run: |")
            .unwrap_or_else(|| panic!("job `{}`: no `run: |` in step `{name}`", self.id));
        let indent = run.len() - run.trim_start().len() + 2;
        let mut script = String::new();
        for line in lines {
            if !line.trim().is_empty() && line.len() - line.trim_start().len() < indent {
                break;
            }
            script.push_str(line.get(indent..).unwrap_or_default());
            script.push('\n');
        }
        script
    }
}

fn jobs(workflow: &str) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::new();
    let mut in_jobs = false;
    for line in workflow.lines() {
        if !line.starts_with(' ') && !line.trim().is_empty() && !line.starts_with('#') {
            in_jobs = line == "jobs:";
            continue;
        }
        if !in_jobs {
            continue;
        }
        let id = line
            .strip_prefix("  ")
            .filter(|rest| !rest.starts_with([' ', '#']))
            .and_then(|rest| rest.strip_suffix(':'));
        match (id, jobs.last_mut()) {
            (Some(id), _) => jobs.push(Job {
                id: id.to_owned(),
                lines: Vec::new(),
            }),
            (None, Some(job)) => job.lines.push(line.to_owned()),
            (None, None) => {}
        }
    }
    jobs
}

fn job<'a>(jobs: &'a [Job], id: &str) -> &'a Job {
    jobs.iter()
        .find(|j| j.id == id)
        .unwrap_or_else(|| panic!("no job `{id}`"))
}

/// The events that trigger a workflow, in any of the `on:` forms.
fn triggers(workflow: &str) -> Vec<String> {
    let mut lines = workflow.lines().skip_while(|l| !l.starts_with("on:"));
    let Some(head) = lines.next() else {
        return Vec::new();
    };
    let inline = head["on:".len()..].trim();
    if !inline.is_empty() {
        return inline
            .trim_matches(['[', ']'])
            .split(',')
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
    }
    lines
        .take_while(|l| l.starts_with(' ') || l.trim().is_empty())
        .filter_map(|l| l.strip_prefix("  "))
        .filter(|l| !l.starts_with([' ', '#', '-']) && !l.trim().is_empty())
        .map(|l| l.split(':').next().unwrap().trim().to_owned())
        .collect()
}

/// The events allowed to start a workflow that has a self-hosted job: the
/// runners serve scheduled and dispatched runs of main only.
const SELF_HOSTED_TRIGGERS: &[&str] = &["schedule", "workflow_dispatch"];

/// Every way a workflow lets a pull request reach a self-hosted runner.
fn violations(workflow: &str) -> Vec<String> {
    let triggers = triggers(workflow);
    let mut found = Vec::new();
    for job in jobs(workflow).iter().filter(|j| j.self_hosted()) {
        for trigger in &triggers {
            if !SELF_HOSTED_TRIGGERS.contains(&trigger.as_str()) {
                found.push(format!(
                    "job `{}` runs on `{}` in a workflow triggered by `{trigger}`",
                    job.id,
                    job.runs_on()
                ));
            }
        }
        if !job
            .key("if")
            .is_some_and(|c| c.contains("github.event_name != 'pull_request'"))
        {
            found.push(format!(
                "job `{}` runs on `{}` without `if: github.event_name != 'pull_request'`",
                job.id,
                job.runs_on()
            ));
        }
    }
    found
}

#[test]
fn p0_bench_02_no_pull_request_job_targets_a_self_hosted_label() {
    let mut self_hosted = Vec::new();
    for (name, workflow) in workflows() {
        let found = violations(&workflow);
        assert!(found.is_empty(), "{name}:\n{}", found.join("\n"));
        self_hosted.extend(
            jobs(&workflow)
                .into_iter()
                .filter(Job::self_hosted)
                .map(|j| format!("{name}:{}", j.id)),
        );
    }
    assert_eq!(
        self_hosted,
        [
            "nightly-bench.yml:bench-macos",
            "nightly-bench.yml:bench-linux"
        ],
        "the jobs on the self-hosted runners"
    );
}

#[test]
fn p0_bench_02_the_self_hosted_rule_classifies_workflows() {
    let job = |runs_on: &str, condition: &str| {
        format!("jobs:\n  x:\n    runs-on: {runs_on}\n{condition}    steps: []\n")
    };
    let guard = "    if: github.event_name != 'pull_request'\n";
    let ok = [
        format!(
            "on:\n  schedule:\n    - cron: \"0 3 * * *\"\n{}",
            job("[self-hosted, bench-linux]", guard)
        ),
        format!("on:\n  pull_request:\n{}", job("ubuntu-24.04", "")),
        format!("on: [pull_request, push]\n{}", job("ubuntu-24.04", "")),
        format!(
            "on:\n  workflow_dispatch:\n{}",
            job("[self-hosted, bench-macos]", guard)
        ),
    ];
    for workflow in &ok {
        assert_eq!(violations(workflow), Vec::<String>::new(), "{workflow}");
    }
    let bad = [
        // A pull request trigger, guarded or not.
        format!("on:\n  pull_request:\n{}", job("[self-hosted, bench-linux]", guard)),
        format!("on: [pull_request, schedule]\n{}", job("[self-hosted]", guard)),
        // pull_request_target and workflow_run pass the guard: their event name
        // is not `pull_request`.
        format!("on:\n  pull_request_target:\n{}", job("[self-hosted, bench-macos]", guard)),
        format!("on:\n  workflow_run:\n    workflows: [CI]\n{}", job("bench-linux", guard)),
        // The guard is missing.
        format!("on:\n  schedule:\n    - cron: \"0 3 * * *\"\n{}", job("[self-hosted, bench-linux]", "")),
        // The label hides in a matrix.
        "on:\n  pull_request:\njobs:\n  x:\n    strategy:\n      matrix:\n        runner: [ubuntu-24.04, bench-macos]\n    runs-on: ${{ matrix.runner }}\n    steps: []\n"
            .to_owned(),
    ];
    for workflow in &bad {
        assert!(!violations(workflow).is_empty(), "not flagged:\n{workflow}");
    }
}

#[test]
fn p0_bench_02_secrets_stay_off_the_self_hosted_runners() {
    for (name, workflow) in workflows() {
        for job in jobs(&workflow).iter().filter(|j| j.self_hosted()) {
            for line in &job.lines {
                let code = line.split(" #").next().unwrap();
                assert!(
                    !code.contains("secrets.") && !code.contains("github.token"),
                    "{name}: job `{}` on a self-hosted runner reads a token: {}",
                    job.id,
                    line.trim()
                );
                assert!(
                    !code.trim_end().ends_with(": write"),
                    "{name}: job `{}` on a self-hosted runner widens the token: {}",
                    job.id,
                    line.trim()
                );
            }
        }
    }
}

#[test]
fn p0_bench_02_only_the_publish_job_can_push() {
    let workflow = read(NIGHTLY);
    let top_level: Vec<&str> = workflow
        .lines()
        .skip_while(|line| *line != "permissions:")
        .skip(1)
        .take_while(|line| line.starts_with(' '))
        .collect();
    assert_eq!(
        top_level,
        ["  contents: read"],
        "the workflow-wide token is read-only"
    );
    // The probe files the offline issue; publish pushes the results with the
    // run's GITHUB_TOKEN. Nothing else writes.
    let expected: BTreeMap<&str, Vec<&str>> = [
        ("probe", vec!["issues: write"]),
        ("publish", vec!["contents: write"]),
    ]
    .into();
    for job in jobs(&workflow) {
        let code = |line: &&String| !line.trim_start().starts_with('#');
        let writes: Vec<&str> = job
            .lines
            .iter()
            .filter(code)
            .map(|line| line.trim())
            .filter(|line| line.ends_with(": write"))
            .collect();
        let want = expected.get(job.id.as_str()).cloned().unwrap_or_default();
        assert_eq!(
            writes, want,
            "job `{}` widens the token differently",
            job.id
        );
        // The one secret is the probe's read-only runner token.
        let secrets: Vec<&str> = job
            .lines
            .iter()
            .filter(code)
            .filter_map(|line| line.split("secrets.").nth(1))
            .map(|rest| rest.split([' ', '}']).next().unwrap())
            .collect();
        let want: &[&str] = if job.id == "probe" {
            &["BENCH_RUNNERS_TOKEN"]
        } else {
            &[]
        };
        assert_eq!(secrets, want, "job `{}` reads other secrets", job.id);
    }
}

#[test]
fn p0_bench_02_nightly_runs_at_03_17_pacific_on_main_only() {
    let workflow = read(NIGHTLY);
    assert_eq!(triggers(&workflow), SELF_HOSTED_TRIGGERS);
    // 03:17, not 03:00: GitHub delays scheduled runs most at the top of the hour.
    assert!(
        workflow.contains("    - cron: \"17 3 * * *\"\n      timezone: \"America/Los_Angeles\"\n"),
        "nightly-bench.yml runs at 03:17 Pacific, daylight saving included"
    );
    let jobs = jobs(&workflow);
    let probe = job(&jobs, "probe");
    assert!(
        probe
            .key("if")
            .is_some_and(|c| c.contains("github.ref == 'refs/heads/main'")),
        "only main's copy of the workflow reaches the runners"
    );
    assert!(
        !probe.self_hosted(),
        "the probe runs on a GitHub-hosted runner"
    );
    for (label, platform) in BENCH_JOBS {
        let bench = job(&jobs, label);
        assert_eq!(
            bench.key("needs"),
            Some("probe"),
            "{label} waits for the probe"
        );
        assert_eq!(
            bench.key("runs-on"),
            Some(format!("[self-hosted, {label}]").as_str())
        );
        assert!(
            bench
                .key("if")
                .is_some_and(|c| c.contains(&format!("needs.probe.outputs.{platform} == 'online'"))),
            "{label} runs only when the probe saw its runner online"
        );
        let script = bench.step_script("Run the harness");
        assert!(
            script.contains(
                "bench/run.sh run --subject duscope --tool-path \"duscope=$DUSCOPE_BIN\""
            ),
            "{label} runs the harness with duscope, built from the checkout, as the subject"
        );
        if *platform == "macos" {
            assert!(
                script.contains("caffeinate -is bench/run.sh run"),
                "bench-macos keeps the laptop awake for the whole run"
            );
        }
    }
    let publish = job(&jobs, "publish");
    assert!(
        !publish.self_hosted(),
        "the results are pushed from a GitHub-hosted runner"
    );
    for job in &jobs {
        assert!(
            job.key("timeout-minutes")
                .is_some_and(|m| m.parse::<u32>().is_ok()),
            "job `{}` has no timeout-minutes",
            job.id
        );
    }
    for (n, line) in workflow.lines().enumerate() {
        let Some((_, rest)) = line.split_once("uses:") else {
            continue;
        };
        let action = rest.split_whitespace().next().unwrap_or_default();
        let sha = action
            .split_once('@')
            .map(|(_, sha)| sha)
            .unwrap_or_default();
        assert!(
            sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) && rest.contains("# v"),
            "nightly-bench.yml:{}: `{action}` is not pinned to a commit SHA with a version comment",
            n + 1
        );
    }
}

/// The job-started hook each bench runner runs before a job it is given
/// (docs/runners.md, "The job-started hook").
const HOOK: &str = "scripts/runners/job-started.sh";

/// The repository whose jobs the runners take.
const REPOSITORY: &str = "kawadeomkar/duscope";

const MAIN: &str = "refs/heads/main";

/// The variables a runner gives a job, by name.
type Vars = Vec<(String, String)>;

/// The variables a runner gives a job of `workflow`, a file under
/// `.github/workflows`, at `git_ref`, started by `event`.
fn job_vars(event: &str, git_ref: &str, workflow: &str) -> Vars {
    [
        ("GITHUB_REPOSITORY", REPOSITORY.to_owned()),
        ("GITHUB_EVENT_NAME", event.to_owned()),
        ("GITHUB_REF", git_ref.to_owned()),
        (
            "GITHUB_WORKFLOW_REF",
            format!("{REPOSITORY}/.github/workflows/{workflow}@{git_ref}"),
        ),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

/// `vars` with `name` set to `value`, or left out when `value` is `None`.
fn with_var(vars: Vars, name: &str, value: Option<&str>) -> Vars {
    vars.into_iter()
        .filter_map(|(n, v)| match (n == name, value) {
            (false, _) => Some((n, v)),
            (true, Some(value)) => Some((n, value.to_owned())),
            (true, None) => None,
        })
        .collect()
}

/// The hook's exit code, stdout and stderr.
struct Verdict {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs the hook as a runner does, with PATH and `vars` its whole
/// environment: the tests may run under Actions, whose own `GITHUB_*`
/// variables must not reach it.
fn run_hook(vars: &[(String, String)]) -> Verdict {
    let out = Command::new(tool("bash", "bash (apt-get install bash)"))
        .arg(root().join(HOOK))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .envs(vars.iter().map(|(name, value)| (name, value)))
        .output()
        .unwrap();
    Verdict {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// Asserts the hook accepted the job: status 0 and the one line that says so.
fn assert_accepted(verdict: &Verdict, event: &str, what: &str) {
    assert_eq!(
        verdict.code,
        Some(0),
        "{what}: refused\n{}{}",
        verdict.stdout,
        verdict.stderr
    );
    assert_eq!(
        verdict.stdout,
        format!(
            "duscope job-started hook: accepted: .github/workflows/nightly-bench.yml@refs/heads/main, {event}\n"
        ),
        "{what}"
    );
    assert_eq!(verdict.stderr, "", "{what}");
}

/// Asserts the hook refused the job: status 1, nothing on stdout, and one
/// line on stderr that gives `why`.
fn assert_refused(verdict: &Verdict, why: &str, what: &str) {
    assert_eq!(
        verdict.code,
        Some(1),
        "{what}: not refused\n{}{}",
        verdict.stdout,
        verdict.stderr
    );
    assert_eq!(verdict.stdout, "", "{what}");
    assert_eq!(
        verdict.stderr.lines().count(),
        1,
        "{what}: {}",
        verdict.stderr
    );
    assert!(
        verdict
            .stderr
            .starts_with(&format!("duscope job-started hook: refused: {why}")),
        "{what}: {}",
        verdict.stderr
    );
}

/// A job the hook refuses: what it is, its variables, and the reason the
/// hook gives.
struct Refused {
    what: String,
    vars: Vars,
    why: String,
}

/// Every kind of job a runner could be given that is not main's nightly.
fn jobs_the_hook_refuses() -> Vec<Refused> {
    let nightly = "nightly-bench.yml";
    let refused = |what: &str, vars: Vars, why: &str| Refused {
        what: what.to_owned(),
        vars,
        why: why.to_owned(),
    };
    let event = |event: &str| format!("the event is {event}, not schedule or workflow_dispatch");
    let mut jobs = vec![
        refused(
            "a pull request's job",
            job_vars("pull_request", "refs/pull/7/merge", nightly),
            &event("pull_request"),
        ),
        refused(
            "a push to a branch",
            job_vars("push", "refs/heads/topic", nightly),
            &event("push"),
        ),
        refused(
            "a push to main",
            job_vars("push", MAIN, nightly),
            &event("push"),
        ),
        // These two run main's copy of a workflow, on main's ref, for code
        // that is not main's.
        refused(
            "pull_request_target",
            job_vars("pull_request_target", MAIN, nightly),
            &event("pull_request_target"),
        ),
        refused(
            "workflow_run",
            job_vars("workflow_run", MAIN, nightly),
            &event("workflow_run"),
        ),
        refused(
            "another branch's schedule",
            job_vars("schedule", "refs/heads/topic", nightly),
            "the ref is refs/heads/topic, not refs/heads/main",
        ),
        refused(
            "another branch's dispatch",
            job_vars("workflow_dispatch", "refs/heads/topic", nightly),
            "the ref is refs/heads/topic, not refs/heads/main",
        ),
        refused(
            "a tag's dispatch",
            job_vars("workflow_dispatch", "refs/tags/v1.0.0", nightly),
            "the ref is refs/tags/v1.0.0, not refs/heads/main",
        ),
        refused(
            "another workflow of main",
            job_vars("schedule", MAIN, "ci.yml"),
            &format!(
                "the workflow is {REPOSITORY}/.github/workflows/ci.yml@refs/heads/main, \
                 not .github/workflows/nightly-bench.yml@refs/heads/main"
            ),
        ),
    ];
    // The hook reads both refs, each whole, and the workflow's repository: a
    // workflow ref that only begins with main's is another branch's.
    for workflow_ref in [
        format!("{REPOSITORY}/.github/workflows/nightly-bench.yml@refs/heads/topic"),
        format!("{REPOSITORY}/.github/workflows/nightly-bench.yml@refs/heads/main-x"),
        format!("{REPOSITORY}/.github/workflows/nightly-bench.yml@refs/heads/main/x"),
        "someone/duscope/.github/workflows/nightly-bench.yml@refs/heads/main".to_owned(),
    ] {
        let vars = job_vars("schedule", MAIN, nightly);
        jobs.push(refused(
            "a workflow of another ref or repository on main's ref",
            with_var(vars, "GITHUB_WORKFLOW_REF", Some(&workflow_ref)),
            &format!("the workflow is {workflow_ref}"),
        ));
    }
    // A workflow's name is the branch's to choose: what the hook prints of it
    // stays one line of plain characters.
    jobs.push(refused(
        "a workflow named with a line break",
        job_vars("schedule", MAIN, "x\n::error::y.yml"),
        &format!("the workflow is {REPOSITORY}/.github/workflows/x???error??y.yml@refs/heads/main"),
    ));
    // A variable the runner did not set, or set empty, refuses the job.
    for name in [
        "GITHUB_REPOSITORY",
        "GITHUB_EVENT_NAME",
        "GITHUB_REF",
        "GITHUB_WORKFLOW_REF",
    ] {
        for value in [None, Some("")] {
            jobs.push(refused(
                &format!("{name} as {value:?}"),
                with_var(job_vars("schedule", MAIN, nightly), name, value),
                &format!("{name} is not set"),
            ));
        }
    }
    jobs
}

/// P5-CI-02: the hook accepts main's nightly, nightly-bench.yml from main
/// started by its schedule or by a dispatch of main, and refuses every other
/// job a runner could be given, each with one line that says why: a pull
/// request's, a push's, another branch's or a tag's copy of nightly-bench.yml,
/// another workflow of main, and a job missing a variable it reads.
#[test]
fn p5_ci_02_the_job_started_hook_takes_mains_nightly_only() {
    for event in ["schedule", "workflow_dispatch"] {
        let vars = job_vars(event, MAIN, "nightly-bench.yml");
        assert_accepted(&run_hook(&vars), event, &format!("main's {event}"));
    }
    for job in jobs_the_hook_refuses() {
        assert_refused(
            &run_hook(&job.vars),
            &job.why,
            &format!("{} {:?}", job.what, job.vars),
        );
    }
    // The hook sees only the variables each case gives it. This test runs
    // again with main's nightly in its own environment: were the test's
    // environment to reach the hook, a case that leaves a variable out would
    // be accepted there. Under main's nightly the environment is that already,
    // and the test runs once.
    let main_nightly = job_vars("schedule", MAIN, "nightly-bench.yml");
    let under_main_nightly = main_nightly
        .iter()
        .all(|(name, value)| std::env::var(name).is_ok_and(|v| v == *value));
    if !under_main_nightly {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "p5_ci_02_the_job_started_hook_takes_mains_nightly_only",
                "--test-threads=1",
            ])
            .envs(main_nightly.iter().map(|(name, value)| (name, value)))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains(" 1 passed;"),
            "with main's nightly in the test's own environment:\n{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Whether `condition` has a `||` outside parentheses and quotes, which would
/// make either side of it enough.
fn has_top_level_or(condition: &str) -> bool {
    let bytes = condition.as_bytes();
    let (mut depth, mut quoted) = (0usize, false);
    for (i, byte) in bytes.iter().enumerate() {
        match byte {
            b'\'' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => depth = depth.saturating_sub(1),
            b'|' if !quoted && depth == 0 && bytes.get(i + 1) == Some(&b'|') => return true,
            _ => {}
        }
    }
    false
}

/// P5-CI-02: every self-hosted job's condition says what the hook holds:
/// main's ref, and the events a workflow with a self-hosted job may have,
/// which are the events the hook accepts on main. Every other event a
/// workflow here has, the hook refuses on main.
#[test]
fn p5_ci_02_the_self_hosted_jobs_say_what_the_hook_holds() {
    let events = SELF_HOSTED_TRIGGERS
        .iter()
        .map(|event| format!("github.event_name == '{event}'"))
        .collect::<Vec<_>>()
        .join(" || ");
    let events = format!("({events})");
    let mut self_hosted = 0;
    let mut other_events = std::collections::BTreeSet::new();
    for (name, workflow) in workflows() {
        other_events.extend(
            triggers(&workflow)
                .into_iter()
                .filter(|t| !SELF_HOSTED_TRIGGERS.contains(&t.as_str())),
        );
        for job in jobs(&workflow).iter().filter(|j| j.self_hosted()) {
            let condition = job.key("if").unwrap_or_default();
            for wanted in [events.as_str(), "github.ref == 'refs/heads/main'"] {
                assert!(
                    condition.contains(wanted),
                    "{name}: job `{}` on a self-hosted runner lacks `{wanted}`: if: {condition}",
                    job.id
                );
            }
            // Each clause holds: none is one side of an `||`.
            assert!(
                !has_top_level_or(condition),
                "{name}: job `{}` on a self-hosted runner joins its clauses with `||`: if: {condition}",
                job.id
            );
            self_hosted += 1;
        }
    }
    assert!(self_hosted > 0, "no job on a self-hosted runner");
    assert!(has_top_level_or("a == 'x' || b"));
    assert!(!has_top_level_or("(a || b) && c == '||'"));
    for event in SELF_HOSTED_TRIGGERS {
        let vars = job_vars(event, MAIN, "nightly-bench.yml");
        assert_accepted(&run_hook(&vars), event, &format!("main's {event}"));
    }
    assert!(
        other_events.contains("pull_request") && other_events.contains("push"),
        "the workflows' other events: {other_events:?}"
    );
    for event in &other_events {
        let vars = job_vars(event, MAIN, "nightly-bench.yml");
        assert_refused(
            &run_hook(&vars),
            &format!("the event is {event}, not schedule or workflow_dispatch"),
            &format!("main's nightly-bench.yml started by {event}"),
        );
    }
}

/// P5-CI-02: docs/runners.md installs the hook at the path the runner's
/// `.env` gives it, on a line of its own, checks that copy by hand with the
/// variables of a pull request's job and of main's nightly (which the hook
/// here refuses and accepts, as the doc says), shows the line an accepted job
/// prints, undoes both steps, and gives the one-time probe of what a
/// workflow's `env:` can reach; docs/github-settings.md points at those steps.
#[test]
fn p5_ci_02_the_runners_doc_installs_the_hook_it_checks() {
    let doc = read(RUNNERS_DOC);
    assert!(
        doc.contains("\n### The job-started hook\n"),
        "{RUNNERS_DOC}"
    );
    let lines: Vec<&str> = doc.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("echo 'ACTIONS_RUNNER_HOOK_JOB_STARTED="))
        .expect("docs/runners.md writes the hook's line into the runner's .env");
    let env_line = &lines[at]["echo 'ACTIONS_RUNNER_HOOK_JOB_STARTED=".len()..];
    // On a line of its own, even when .env's last line has no newline.
    assert_eq!(
        lines[at - 1],
        "[ -z \"$(sudo tail -c 1 ~runner/actions-runner/.env)\" ] || echo | sudo -u runner tee -a ~runner/actions-runner/.env",
        "the line before step 2's echo ends .env's last line first"
    );
    let (installed, rest) = env_line.split_once('\'').unwrap();
    assert_eq!(
        rest, " | sudo -u runner tee -a ~runner/actions-runner/.env",
        "the runner's .env, written as runner"
    );
    let (dir, _) = installed.rsplit_once('/').unwrap();
    assert!(
        installed.starts_with('/') && !installed.contains("actions-runner"),
        "the hook lives outside the runner's directory: {installed}"
    );
    for line in [
        format!("sudo install -d -o root -g 0 -m 755 {dir}"),
        format!("sudo install -o root -g 0 -m 755 {HOOK} {installed}"),
        "sudo -u runner sed -i.bak '/^ACTIONS_RUNNER_HOOK_JOB_STARTED=/d' ~runner/actions-runner/.env"
            .to_owned(),
        format!("sudo rm -r {dir}"),
        "sudo launchctl bootstrap system /Library/LaunchDaemons/actions.runner.kawadeomkar-duscope.bench-macos.plist"
            .to_owned(),
        "sudo systemctl restart actions.runner.kawadeomkar-duscope.bench-linux.service".to_owned(),
    ] {
        assert!(
            doc.lines().any(|l| l.split("  #").next().unwrap().trim_end() == line),
            "{RUNNERS_DOC} lacks the line `{line}`"
        );
    }
    // The hand checks run the installed copy; the copy here gives the exit
    // status the doc says each gives.
    let checks: Vec<Vars> = doc
        .lines()
        .filter_map(|l| l.strip_prefix("sudo -u runner env -i "))
        .map(|l| {
            let (vars, command) = l.split_once(" bash ").unwrap();
            assert_eq!(command, format!("{installed}; echo \"exit $?\""));
            vars.split_whitespace()
                .map(|v| {
                    let (name, value) = v.split_once('=').unwrap();
                    (name.to_owned(), value.to_owned())
                })
                .collect()
        })
        .collect();
    assert_eq!(checks.len(), 2, "a refused job and an accepted one");
    assert_refused(
        &run_hook(&checks[0]),
        "the event is pull_request",
        "the doc's first check",
    );
    assert_accepted(&run_hook(&checks[1]), "schedule", "the doc's second check");
    // The line an accepted job's Set up runner step shows, as the hook prints it.
    let accepted = run_hook(&job_vars("workflow_dispatch", MAIN, "nightly-bench.yml"));
    let prose = doc.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        prose.contains(&format!("`{}`", accepted.stdout.trim())),
        "{RUNNERS_DOC} quotes another line than the hook prints: {}",
        accepted.stdout
    );
    assert_the_probe(&doc);
    let settings = read("docs/github-settings.md");
    assert!(
        settings.contains(HOOK) && settings.contains("(runners.md#the-job-started-hook)"),
        "docs/github-settings.md points at the hook's steps"
    );
}

/// docs/runners.md's probe, once: a branch's workflow on bench-linux that
/// sets main's values and a `BASH_ENV` marker at workflow and at job level,
/// which the hook must refuse as the push it is, with no marker in the log.
fn assert_the_probe(doc: &str) {
    let prose = doc.split_whitespace().collect::<Vec<_>>().join(" ");
    let section = doc
        .split("\n#### The probe, once\n")
        .nth(1)
        .expect("docs/runners.md has the one-time probe")
        .split("\n## ")
        .next()
        .unwrap();
    for line in [
        "on: push",
        "runs-on: [self-hosted, bench-linux]",
        "- run: echo the job ran",
        "git push origin --delete hook-probe && git switch main && git branch -D hook-probe",
    ] {
        assert!(
            section.lines().any(|l| l.trim() == line),
            "the probe lacks `{line}`"
        );
    }
    let bash_env = "$(echo duscope-hook-env-probe-$((6*7)) >&2)";
    let main_values = job_vars("schedule", MAIN, "nightly-bench.yml")
        .into_iter()
        .filter(|(name, _)| name != "GITHUB_REPOSITORY");
    for (name, value) in main_values.chain([("BASH_ENV".to_owned(), format!("'{bash_env}'"))]) {
        let line = format!("{name}: {value}");
        assert_eq!(
            section.lines().filter(|l| l.trim() == line).count(),
            2,
            "the probe sets `{line}` at workflow and at job level"
        );
    }
    // Only bash expanding BASH_ENV prints the marker the doc looks for.
    let marker = Command::new(tool("bash", "bash (apt-get install bash)"))
        .args(["-c", "true"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("BASH_ENV", bash_env)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&marker.stderr),
        "duscope-hook-env-probe-42\n"
    );
    assert!(
        prose.contains("`duscope-hook-env-probe-42`") && !section.contains("probe-42 >&2"),
        "the probe's marker differs from its text"
    );
    // The refusal it expects is the hook's for the probe's own push.
    let refusal = run_hook(&job_vars("push", "refs/heads/hook-probe", "hook-probe.yml"));
    let reason = refusal.stderr.split(';').next().unwrap();
    assert!(
        prose.contains(&format!("`{reason}`")),
        "{RUNNERS_DOC} expects another refusal than the hook prints: {reason}"
    );
}

/// A scratch directory with a stand-in for `gh` on PATH, for running a step
/// of nightly-bench.yml as GitHub runs it (`bash --noprofile --norc -eo
/// pipefail`).
struct Step {
    _temp: tempfile::TempDir,
    dir: PathBuf,
}

/// Logs each call's arguments to `$STUB_DIR/gh.log` and answers `api` and
/// `issue list` from the JSON files in `$STUB_DIR`, applying `--jq` as gh does.
const GH_STUB: &str = r#"#!/usr/bin/env bash
printf '%s\n' "$*" >> "$STUB_DIR/gh.log"
filter=""
prev=""
for arg in "$@"; do
  if [[ $prev == --jq ]]; then filter=$arg; fi
  prev=$arg
done
answer() {
  if [[ ! -f $STUB_DIR/$1 ]]; then echo "gh stub: no answer $1" >&2; exit 1; fi
  if [[ -n $filter ]]; then jq -rc "$filter" "$STUB_DIR/$1"; else cat "$STUB_DIR/$1"; fi
}
case "$1 $2" in
  "api --paginate") answer runners.json ;;
  "issue list") answer issues.json ;;
  "issue create") echo "https://github.com/kawadeomkar/duscope/issues/7" ;;
  "issue comment"|"issue close"|"issue edit"|"issue pin") ;;
  api\ *)
    case $2 in
      */actions/workflows/*) answer runs.json ;;
      */jobs) id=${2%/jobs}; answer "jobs-${id##*/}.json" ;;
      *) echo "gh stub: unexpected endpoint $2" >&2; exit 1 ;;
    esac ;;
  *) echo "gh stub: unexpected call: $*" >&2; exit 1 ;;
esac
"#;

/// The path of `program` on `PATH`, or a panic that names it and how to get
/// it: a missing tool would otherwise surface as `Os { code: 2 }` from the
/// `output().unwrap()` of its first command.
fn tool(program: &str, how: &str) -> PathBuf {
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join(program))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("install {program}: {how}"))
}

/// The tools the steps and their stand-ins run, each with how to get it.
const STEP_TOOLS: &[(&str, &str)] = &[
    ("bash", "bash (apt-get install bash)"),
    (
        "jq",
        "jq (it ships with macOS 15 and later; apt-get install jq)",
    ),
    (
        "git",
        "git (Xcode's command line tools; apt-get install git)",
    ),
];

impl Step {
    fn new() -> Step {
        for (program, how) in STEP_TOOLS {
            tool(program, how);
        }
        let temp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(temp.path()).unwrap();
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(dir.join("runner-temp")).unwrap();
        let step = Step { _temp: temp, dir };
        step.stub("gh", GH_STUB);
        step
    }

    /// Puts an executable `name` holding `script` first on the step's PATH.
    fn stub(&self, name: &str, script: &str) {
        let path = self.dir.join("bin").join(name);
        fs::write(&path, script).unwrap();
        let mut mode = fs::metadata(&path).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o755);
        fs::set_permissions(&path, mode).unwrap();
    }

    fn answer(&self, name: &str, json: &str) {
        fs::write(self.dir.join(name), json).unwrap();
    }

    /// Runs `script` in `cwd` with the runner's variables and `vars`.
    fn run(&self, script: &str, cwd: &Path, vars: &[(&str, &str)]) -> Output {
        let path = self.dir.join("step.sh");
        fs::write(&path, script).unwrap();
        let _ = fs::remove_file(self.dir.join("output"));
        let mut search = vec![self.dir.join("bin")];
        search.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        Command::new("bash")
            .args(["--noprofile", "--norc", "-eo", "pipefail"])
            .arg(&path)
            .current_dir(cwd)
            .env("PATH", std::env::join_paths(search).unwrap())
            .env("STUB_DIR", &self.dir)
            .env("GH_TOKEN", "stub")
            .env("GITHUB_REPOSITORY", "kawadeomkar/duscope")
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_RUN_ID", "100")
            .env("GITHUB_OUTPUT", self.dir.join("output"))
            .env("RUNNER_TEMP", self.dir.join("runner-temp"))
            .envs(vars.iter().copied())
            .output()
            .unwrap()
    }

    /// The step's `$GITHUB_OUTPUT` as key-value pairs.
    fn outputs(&self) -> BTreeMap<String, String> {
        fs::read_to_string(self.dir.join("output"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    /// The `gh` calls that change something: issues opened, edited,
    /// commented on, closed or pinned.
    fn writes(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("gh.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| {
                [
                    "issue create",
                    "issue comment",
                    "issue close",
                    "issue edit",
                    "issue pin",
                ]
                .iter()
                .any(|w| l.starts_with(w))
            })
            .map(|l| l.split(" --").next().unwrap().to_owned())
            .collect()
    }
}

fn succeeded(out: &Output, what: &str) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{what} failed ({}):\nstdout: {stdout}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn runner(status: &str, label: &str) -> String {
    format!(
        r#"{{"status": "{status}", "labels": [{{"name": "self-hosted"}}, {{"name": "{label}"}}]}}"#
    )
}

#[test]
fn p0_bench_02_an_offline_runner_is_skipped_with_a_notice() {
    let script = job(&jobs(&read(NIGHTLY)), "probe").step_script("Which bench runners are online");
    let cases: &[(Option<Vec<String>>, &str, &str)] = &[
        (
            Some(vec![
                runner("online", "bench-macos"),
                runner("online", "bench-linux"),
            ]),
            "online",
            "online",
        ),
        (
            Some(vec![
                runner("online", "bench-macos"),
                runner("offline", "bench-linux"),
            ]),
            "online",
            "offline",
        ),
        // A second runner with the label counts when it is online.
        (
            Some(vec![
                runner("offline", "bench-macos"),
                runner("online", "bench-macos"),
                runner("online", "bench-linux"),
            ]),
            "online",
            "online",
        ),
        (
            Some(vec![runner("offline", "bench-macos")]),
            "offline",
            "missing",
        ),
        // The API cannot be read: no token, or one without Administration read.
        (None, "unknown", "unknown"),
    ];
    // A run that measures bench-macos: a scheduled one once MACOS_NIGHTLY is
    // true. The event is always named, since the tests may run under Actions.
    let measured = [
        ("GITHUB_EVENT_NAME", "schedule"),
        ("MACOS_NIGHTLY", "true"),
        ("MACOS_DISPATCH", "false"),
    ];
    for (runners, macos, linux) in cases {
        let step = Step::new();
        if let Some(runners) = runners {
            step.answer(
                "runners.json",
                &format!(r#"{{"runners": [{}]}}"#, runners.join(", ")),
            );
        }
        let stdout = succeeded(&step.run(&script, &step.dir, &measured), "the probe");
        let outputs = step.outputs();
        let want = BTreeMap::from([
            ("linux".to_owned(), (*linux).to_owned()),
            ("macos".to_owned(), (*macos).to_owned()),
        ]);
        assert_eq!(outputs, want, "{runners:?}\n{stdout}");
        let notices = stdout.matches("::notice").count();
        let expected = match (*macos, *linux) {
            ("unknown", _) => 1,
            _ => [*macos, *linux].iter().filter(|s| **s != "online").count(),
        };
        assert_eq!(notices, expected, "{runners:?}\n{stdout}");
    }
}

#[test]
fn p0_bench_02_a_paused_macos_runner_runs_only_on_a_dispatch_that_asks() {
    let workflow = read(NIGHTLY);
    // Paused: scheduled runs leave bench-macos out (docs/runners.md, "Paused").
    assert!(
        workflow.contains("  MACOS_NIGHTLY: \"false\"\n"),
        "MACOS_NIGHTLY"
    );
    assert!(
        workflow.contains("  MACOS_DISPATCH: ${{ inputs.macos && 'true' || 'false' }}\n"),
        "MACOS_DISPATCH"
    );
    let script = job(&jobs(&workflow), "probe").step_script("Which bench runners are online");
    let both = [
        runner("online", "bench-macos"),
        runner("online", "bench-linux"),
    ];
    // (event, MACOS_NIGHTLY, MACOS_DISPATCH, bench-macos's status)
    let cases = [
        ("schedule", "false", "false", "paused"),
        ("schedule", "true", "false", "online"),
        ("workflow_dispatch", "false", "false", "paused"),
        ("workflow_dispatch", "false", "true", "online"),
        // A dispatch goes by its input alone.
        ("workflow_dispatch", "true", "false", "paused"),
    ];
    for (event, nightly, dispatch, macos) in cases {
        let step = Step::new();
        step.answer(
            "runners.json",
            &format!(r#"{{"runners": [{}]}}"#, both.join(", ")),
        );
        let vars = [
            ("GITHUB_EVENT_NAME", event),
            ("MACOS_NIGHTLY", nightly),
            ("MACOS_DISPATCH", dispatch),
        ];
        let stdout = succeeded(&step.run(&script, &step.dir, &vars), "the probe");
        let outputs = step.outputs();
        assert_eq!(outputs["macos"], macos, "{vars:?}\n{stdout}");
        assert_eq!(outputs["linux"], "online", "{vars:?}\n{stdout}");
        assert_eq!(
            stdout.contains("bench-macos is paused"),
            macos == "paused",
            "{vars:?}\n{stdout}"
        );
    }
}

#[test]
fn p0_bench_02_two_consecutive_skips_open_the_offline_issue() {
    let script =
        job(&jobs(&read(NIGHTLY)), "probe").step_script("Open, update or close the offline issue");
    let open_issue = r#"[{"number": 7, "title": "nightly-bench offline"}, {"number": 3, "title": "nightly-bench offline, old"}]"#;
    let runs = r#"{"workflow_runs": [{"id": 100, "status": "in_progress"}, {"id": 99, "status": "completed"}, {"id": 98, "status": "completed"}]}"#;
    let jobs99 = |linux: &str| {
        format!(
            r#"{{"jobs": [{{"name": "probe", "conclusion": "success"}}, {{"name": "bench-macos", "conclusion": "success"}}, {{"name": "bench-linux", "conclusion": "{linux}"}}]}}"#
        )
    };
    // (Linux now, its job in run 99, an open issue?, the writes expected)
    let cases: &[(&str, Option<&str>, bool, &[&str])] = &[
        // A first skip opens nothing.
        ("offline", Some("success"), false, &[]),
        // There is no earlier run.
        ("offline", None, false, &[]),
        // The second skip in a row opens and pins the issue...
        (
            "offline",
            Some("skipped"),
            false,
            &[
                "issue create",
                "issue pin https://github.com/kawadeomkar/duscope/issues/7",
            ],
        ),
        // ...or, when it is open, updates its description, which notifies no one.
        ("missing", Some("skipped"), true, &["issue edit 7"]),
        // Both runners online: the open issue is closed.
        (
            "online",
            Some("skipped"),
            true,
            &["issue comment 7", "issue close 7"],
        ),
        ("online", Some("success"), false, &[]),
    ];
    for (linux, before, open, want) in cases {
        let step = Step::new();
        step.answer("issues.json", if *open { open_issue } else { "[]" });
        match before {
            Some(conclusion) => {
                step.answer("runs.json", runs);
                step.answer("jobs-99.json", &jobs99(conclusion));
            }
            None => step.answer(
                "runs.json",
                r#"{"workflow_runs": [{"id": 100, "status": "in_progress"}]}"#,
            ),
        }
        let out = step.run(&script, &step.dir, &[("MACOS", "online"), ("LINUX", linux)]);
        let stdout = succeeded(&out, "the offline-issue step");
        assert_eq!(
            step.writes(),
            *want,
            "linux {linux}, before {before:?}, open {open}\n{stdout}"
        );
    }
    // A paused bench-macos is not down: it opens no issue however often it was
    // skipped, and with bench-linux online the open issue is closed.
    let jobs_paused = r#"{"jobs": [{"name": "probe", "conclusion": "success"}, {"name": "bench-macos", "conclusion": "skipped"}, {"name": "bench-linux", "conclusion": "success"}]}"#;
    for (open, want) in [
        (false, &[][..]),
        (true, &["issue comment 7", "issue close 7"][..]),
    ] {
        let step = Step::new();
        step.answer("issues.json", if open { open_issue } else { "[]" });
        step.answer("runs.json", runs);
        step.answer("jobs-99.json", jobs_paused);
        let out = step.run(
            &script,
            &step.dir,
            &[("MACOS", "paused"), ("LINUX", "online")],
        );
        let stdout = succeeded(&out, "the offline-issue step");
        assert_eq!(step.writes(), want, "paused, open {open}\n{stdout}");
    }
    // The issue it opens is titled as the spec names it and links the run.
    let step = Step::new();
    step.answer("issues.json", "[]");
    step.answer("runs.json", runs);
    step.answer("jobs-99.json", &jobs99("skipped"));
    succeeded(
        &step.run(
            &script,
            &step.dir,
            &[("MACOS", "online"), ("LINUX", "offline")],
        ),
        "the offline-issue step",
    );
    let log = fs::read_to_string(step.dir.join("gh.log")).unwrap();
    let create = log.lines().find(|l| l.starts_with("issue create")).unwrap();
    assert!(create.contains("--title nightly-bench offline"), "{create}");
    assert!(create.contains("bench-linux"), "{create}");
    assert!(
        log.contains("https://github.com/kawadeomkar/duscope/actions/runs/100"),
        "{log}"
    );
}

/// A stand-in for `cargo run ... -p mktree -- --out DIR`: writes DIR's
/// record with `build_ms = $BUILD_MS`, or without one when that is unset.
const CARGO_STUB: &str = r#"#!/usr/bin/env bash
out=""
prev=""
for arg in "$@"; do
  if [[ $prev == --out ]]; then out=$arg; fi
  prev=$arg
done
if [[ -z $out ]]; then echo "cargo stub: no --out in: $*" >&2; exit 1; fi
mkdir -p "$out"
if [[ -n ${BUILD_MS:-} ]]; then echo "build_ms = $BUILD_MS" > "$out/record.toml"; else : > "$out/record.toml"; fi
"#;

#[test]
fn p0_bench_02_bench_runners_hold_the_fixture_tree_to_its_budget() {
    const STEP: &str = "Fixture tree within its 30-second budget";
    let jobs = jobs(&read(NIGHTLY));
    for (label, _) in BENCH_JOBS {
        let job = job(&jobs, label);
        // It runs when the harness failed too: the two checks are separate.
        let at = job
            .lines
            .iter()
            .position(|l| l.trim() == format!("- name: {STEP}"))
            .unwrap_or_else(|| panic!("job `{label}` has no step `{STEP}`"));
        assert_eq!(
            job.lines[at + 1].trim(),
            "if: ${{ !cancelled() }}",
            "{label}"
        );
        let script = job.step_script(STEP);
        assert!(script.contains("-p mktree -- --out"), "{label}: {script}");

        let step = Step::new();
        step.stub("cargo", CARGO_STUB);
        step.stub("rustup", "#!/usr/bin/env bash\n");
        step.stub("caffeinate", "#!/usr/bin/env bash\nshift\nexec \"$@\"\n");
        let home = step.dir.join("bench-home");
        let home = home.to_str().unwrap();
        for (ms, within) in [(Some("12345"), true), (Some("30000"), false), (None, false)] {
            let mut vars = vec![("BENCH_HOME", home)];
            vars.extend(ms.map(|ms| ("BUILD_MS", ms)));
            let out = step.run(&script, &root(), &vars);
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert_eq!(
                out.status.success(),
                within,
                "{label}, build_ms {ms:?}: {stdout}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            if !within {
                assert!(
                    stdout.contains("::error title=nightly-bench::"),
                    "{label}: {stdout}"
                );
            }
            assert!(!step.dir.join("runner-temp/fixtures").exists());
        }
    }
}

#[test]
fn p0_bench_02_macos_cold_runs_read_a_disk_image_the_cold_command_remounts() {
    let script = job(&jobs(&read(NIGHTLY)), "bench-macos").step_script("Run the harness");
    let step = Step::new();
    let calls = step.dir.join("calls.log");
    let record = |name: &str| format!("#!/usr/bin/env bash\necho \"{name} $*\" >> \"$CALLS\"\n");
    step.stub("hdiutil", &record("hdiutil"));
    // caffeinate stands in for the harness run it wraps: one argument a line.
    step.stub(
        "caffeinate",
        "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > \"$STUB_DIR/harness-args\"\n",
    );
    step.stub(
        "mount",
        "#!/usr/bin/env bash\n[[ -z $MOUNTED ]] || echo \"/dev/disk9s1 on $MOUNTED (apfs, local, journaled)\"\n",
    );
    let home = step.dir.join("bench-home");
    let (image, volume) = (home.join("trees.sparsebundle"), home.join("trees-volume"));
    let vars = |mounted: &str| -> Vec<(String, String)> {
        [
            ("BENCH_HOME", home.to_str().unwrap()),
            ("CALLS", calls.to_str().unwrap()),
            ("MOUNTED", mounted),
            ("TREES", "T1"),
            ("COMPETITORS", "none"),
            ("MACOS_COLD_COMPETITORS", "dua,du"),
            ("MODE", "cold"),
            ("SCALE", "1"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
    };
    let run = |mounted: &str| -> Vec<String> {
        let _ = fs::remove_file(&calls);
        let vars = vars(mounted);
        let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        succeeded(&step.run(&script, &root(), &vars), "the macOS harness step");
        fs::read_to_string(&calls)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    };

    // The first night creates the image and attaches it.
    let logged = run("");
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert!(
        logged[0].starts_with("hdiutil create ") && logged[0].ends_with(image.to_str().unwrap())
    );
    assert_eq!(
        logged[1],
        format!(
            "hdiutil attach -quiet -nobrowse -noverify -noautoopen -mountpoint {} {}",
            volume.display(),
            image.display()
        )
    );
    let args = fs::read_to_string(step.dir.join("harness-args")).unwrap();
    let args: Vec<&str> = args.lines().collect();
    let after = |flag: &str| args[args.iter().position(|a| *a == flag).unwrap() + 1];
    // Warm runs read the trees on the internal disk; cold runs read the image's,
    // pairing the subject with dua and du only.
    assert_eq!(after("--trees-dir"), home.join("trees").to_str().unwrap());
    assert_eq!(
        after("--cold-trees-dir"),
        volume.join("trees").to_str().unwrap()
    );
    assert_eq!(after("--cold-competitors"), "dua,du");
    // The script's path is the step's `$PWD`, which bash may spell through
    // a symbolic link where the test's root does not, or the other way: the
    // same file.
    let cold = after("--cold-cmd");
    let operands = format!(" --remount {} {}", image.display(), volume.display());
    let script = cold
        .strip_suffix(&operands)
        .unwrap_or_else(|| panic!("{cold:?} does not end in {operands:?}"));
    assert_eq!(
        fs::canonicalize(script).unwrap(),
        fs::canonicalize(root().join("bench/drop-caches.sh")).unwrap(),
        "{cold:?}"
    );

    // A later night finds it, attached or not.
    fs::create_dir_all(&image).unwrap();
    assert!(run(volume.to_str().unwrap()).is_empty());
    assert_eq!(run("").len(), 1);
}

#[test]
fn p1_bench_01_macos_sweeps_read_the_trees_the_harness_reads() {
    let jobs = jobs(&read(NIGHTLY));
    let macos = job(&jobs, "bench-macos");
    let step = Step::new();
    // caffeinate stands in for the command it wraps: one argument a line.
    step.stub(
        "caffeinate",
        "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > \"$STUB_DIR/args\"\n",
    );
    // The image exists and is attached, so the harness step leaves it as it is.
    step.stub("hdiutil", "#!/usr/bin/env bash\nexit 1\n");
    step.stub(
        "mount",
        "#!/usr/bin/env bash\necho \"/dev/disk9s1 on $MOUNTED (apfs, local, journaled)\"\n",
    );
    let home = step.dir.join("bench-home");
    fs::create_dir_all(home.join("trees.sparsebundle")).unwrap();
    let volume = home.join("trees-volume");
    let vars = [
        ("BENCH_HOME", home.to_str().unwrap()),
        ("MOUNTED", volume.to_str().unwrap()),
        ("DUSCOPE_BIN", "/usr/local/bin/duscope"),
        ("TREES", "T1"),
        ("COMPETITORS", "none"),
        ("MACOS_COLD_COMPETITORS", "dua,du"),
        ("MODE", "both"),
        ("SCALE", "1"),
    ];
    let args = |name: &str| -> Vec<String> {
        succeeded(&step.run(&macos.step_script(name), &root(), &vars), name);
        fs::read_to_string(step.dir.join("args"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let after = |args: &[String], flag: &str| -> String {
        args[args.iter().position(|a| a == flag).unwrap() + 1].clone()
    };
    let harness = args("Run the harness");
    let sweep = args("Thread sweep");
    assert!(sweep.iter().any(|a| a == "sweep"), "{sweep:?}");
    // Warm sweeps read the trees on the internal disk, cold sweeps the image's,
    // dropping the caches as the harness does.
    for flag in ["--trees-dir", "--cold-trees-dir", "--cold-cmd"] {
        assert_eq!(after(&sweep, flag), after(&harness, flag), "{flag}");
    }
    assert_eq!(
        after(&sweep, "--trees-dir"),
        home.join("trees").to_str().unwrap()
    );
}

/// A scratch checkout for a step that runs `bench/run.sh`: the harness's
/// own Python files, and for `bench/run.sh` a stand-in that writes its
/// arguments, one a line, to `$STUB_DIR/args` and names a result file.
fn checkout_with_a_stub_harness(step: &Step) -> PathBuf {
    let bench = step.dir.join("harness-checkout/bench");
    fs::create_dir_all(&bench).unwrap();
    for entry in fs::read_dir(root().join("bench")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "py") {
            fs::copy(&path, bench.join(path.file_name().unwrap())).unwrap();
        }
    }
    step.stub(
        "harness-stub",
        "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > \"$STUB_DIR/args\"\necho result > \"$STUB_DIR/result.json\"\n\
         echo \"$STUB_DIR/result.json\"\n",
    );
    fs::copy(step.dir.join("bin/harness-stub"), bench.join("run.sh")).unwrap();
    bench.parent().unwrap().to_path_buf()
}

/// What `script`, run with the harness's modules to import, prints as JSON.
fn harness_python(script: &str, args: &[&str]) -> Value {
    let out = Command::new(python())
        .args(["-B", "-E", "-s", "-c"])
        .arg(format!(
            "import json, sys\nsys.path.insert(0, 'bench')\n{script}"
        ))
        .args(args)
        .current_dir(root())
        .output()
        .unwrap();
    serde_json::from_str(&succeeded(&out, script)).unwrap()
}

/// P5-BENCH-09B: bench-linux's nightly times diskus at its default and, as
/// commands of their own, at each other count the acceptance run's pick part
/// chooses among (bench/acceptance.py), by the same names and with the pinned
/// binary the harness installs, whenever it measures diskus at all.
#[test]
fn p5_bench_09b_the_linux_nightly_times_diskus_at_the_counts_the_judge_picks_among() {
    let script = job(&jobs(&read(NIGHTLY)), "bench-linux").step_script("Run the harness");
    let step = Step::new();
    let checkout = checkout_with_a_stub_harness(&step);
    // A space in the path: the command line must keep the binary one word.
    let home = step.dir.join("bench home");
    let python = python();
    // The `--command` tools the step's harness arguments name, read by the
    // harness's own parser: each one's words.
    let commands = |competitors: &str| -> Value {
        let _ = fs::remove_file(step.dir.join("args"));
        let vars = [
            ("BENCH_HOME", home.to_str().unwrap()),
            ("DUSCOPE_BIN", "/usr/local/bin/duscope"),
            ("PYTHON", python.to_str().unwrap()),
            ("TREES", "all"),
            ("COMPETITORS", competitors),
            ("MODE", "both"),
            ("SCALE", "1"),
        ];
        succeeded(&step.run(&script, &checkout, &vars), competitors);
        assert_eq!(step.outputs()["status"], "0", "{competitors}");
        let args = fs::read_to_string(step.dir.join("args")).unwrap();
        let args: Vec<&str> = args.lines().collect();
        harness_python(
            "import harness, shlex\n\
             args = harness.parser().parse_args(sys.argv[1:])\n\
             assert (args.mode, args.trees, args.competitors) == ('both', 'all', sys.argv[sys.argv.index('--competitors') + 1])\n\
             print(json.dumps({n: shlex.split(c) for n, c in harness._pairs(args.command, '--command').items()}))",
            &args,
        )
    };
    let binary = home.join("tools/bin/diskus");
    let picks = harness_python(
        "import acceptance, os, tools\n\
         cores = os.cpu_count()\n\
         found = {m: acceptance.pick_candidates('linux', m, tools.COMPETITORS, cores) for m in ('warm', 'cold')}\n\
         print(json.dumps(sorted({n for names in found.values() for n in names if n.startswith('diskus-j')})))",
        &[],
    );
    let picks: Vec<&str> = picks
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect();
    assert_eq!(picks.len(), 2, "{picks:?}");
    let want: BTreeMap<&str, Value> = picks
        .iter()
        .map(|name| {
            let count = name.strip_prefix("diskus-j").unwrap();
            (
                *name,
                json!([binary.to_str().unwrap(), "{tree}", "-j", count]),
            )
        })
        .collect();
    assert_eq!(commands("all"), json!(want));
    assert_eq!(commands("du, diskus"), json!(want));
    // Without diskus there is no binary to run.
    for competitors in ["pdu,fdu", "none"] {
        assert_eq!(commands(competitors), json!({}), "{competitors}");
    }
}

/// P5-BENCH-09B: each bench job runs the timing tests no pull request runs,
/// once, on the night's trees and with the night's duscope, whatever an
/// earlier step did; and each name `bench/run.sh timings` gives `cargo test
/// --exact`, which answers a name no test has with a pass, is an ignored test
/// in the file a panic is matched against, with the bounds' messages the
/// harness knows a miss by.
#[test]
fn p5_bench_09b_the_nightly_runs_each_timing_test_by_a_name_that_exists() {
    let jobs = jobs(&read(NIGHTLY));
    let step = Step::new();
    let checkout = checkout_with_a_stub_harness(&step);
    step.stub(
        "caffeinate",
        "#!/usr/bin/env bash\n[[ $1 == -is ]] || exit 9\nshift\nexec \"$@\"\n",
    );
    for name in ["bench-macos", "bench-linux"] {
        let job = job(&jobs, name);
        let at = job
            .lines
            .iter()
            .position(|line| line.trim() == "- name: Timing tests")
            .unwrap();
        assert_eq!(
            job.lines[at + 1].trim(),
            "if: ${{ !cancelled() }}",
            "{name}"
        );
        let script = job.step_script("Timing tests");
        assert_eq!(script.contains("caffeinate -is "), name == "bench-macos");
        let _ = fs::remove_file(step.dir.join("args"));
        let vars = [
            ("BENCH_HOME", "/bench home"),
            ("DUSCOPE_BIN", "/night/duscope"),
        ];
        succeeded(&step.run(&script, &checkout, &vars), name);
        assert_eq!(
            fs::read_to_string(step.dir.join("args")).unwrap(),
            "timings\n--duscope\n/night/duscope\n--trees-dir\n/bench home/trees\n",
            "{name}"
        );
    }
    let tests = harness_python(
        "import harness\n\
         print(json.dumps([[t.source, t.name.split('::')[-1], list(t.missed)] for t in harness.TIMINGS]))",
        &[],
    );
    let tests = tests.as_array().unwrap();
    assert_eq!(tests.len(), 11);
    for test in tests {
        let (source, name) = (test[0].as_str().unwrap(), test[1].as_str().unwrap());
        let text = read(source);
        let (before, after) = text
            .split_once(&format!("\nfn {name}() {{\n"))
            .unwrap_or_else(|| panic!("no test {name} in {source}"));
        let attributes = before.rsplit("\n\n").next().unwrap();
        assert!(
            attributes.contains("#[test]\n#[ignore"),
            "{name}: {attributes}"
        );
        let body = after.split("\n}\n").next().unwrap();
        for message in test[2].as_array().unwrap() {
            let message = format!("\"{}\"", message.as_str().unwrap());
            assert!(body.contains(&message), "{name}: {message}");
        }
    }
}

/// git with a private configuration and no automatic maintenance.
fn git(step: &Step, cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", step.dir.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", &step.dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// A throwaway origin repository with a `main` branch, for running the publish
/// step against.
struct Origin {
    step: Step,
    script: String,
    url: String,
}

impl Origin {
    fn new() -> Origin {
        let script = job(&jobs(&read(NIGHTLY)), "publish")
            .step_script("Commit the result files to bench-results");
        let step = Step::new();
        fs::write(
            step.dir.join("gitconfig"),
            "[user]\n\tname = Bench Test\n\temail = bench-test@example.invalid\n\
             [init]\n\tdefaultBranch = main\n[advice]\n\tdetachedHead = false\n\
             [maintenance]\n\tauto = false\n[receive]\n\tautogc = false\n",
        )
        .unwrap();
        let origin = step.dir.join("origin.git");
        let url = format!("file://{}", origin.display());
        git(
            &step,
            &step.dir,
            &["init", "-q", "--bare", origin.to_str().unwrap()],
        );
        let work = step.dir.join("work");
        git(&step, &step.dir, &["init", "-q", work.to_str().unwrap()]);
        fs::write(work.join("README.md"), "main\n").unwrap();
        // The step compares each result with bench/compare.py from main.
        fs::create_dir_all(work.join("bench")).unwrap();
        fs::copy(
            root().join("bench/compare.py"),
            work.join("bench/compare.py"),
        )
        .unwrap();
        git(&step, &work, &["add", "-A"]);
        git(&step, &work, &["commit", "-q", "-m", "main"]);
        git(&step, &work, &["push", "-q", &url, "main"]);
        Origin { step, script, url }
    }

    /// A git command on the origin repository.
    fn query(&self, what: &[&str]) -> String {
        let git_dir = self.step.dir.join("origin.git");
        let mut args = vec!["--git-dir", git_dir.to_str().unwrap()];
        args.extend_from_slice(what);
        git(&self.step, &self.step.dir, &args)
    }

    /// Runs the step with these result files downloaded, in a fresh checkout of
    /// main as actions/checkout leaves it; returns its stdout.
    fn publish(&self, files: &[(&str, &str)]) -> String {
        self.publish_run("100", files)
    }

    /// `publish` as the workflow run `run`.
    fn publish_run(&self, run: &str, files: &[(&str, &str)]) -> String {
        let dir = &self.step.dir;
        let results = dir.join("runner-temp/results");
        let _ = fs::remove_dir_all(&results);
        fs::create_dir_all(&results).unwrap();
        for (name, body) in files {
            fs::write(results.join(name), body).unwrap();
        }
        let checkout = dir.join("checkout");
        let _ = fs::remove_dir_all(&checkout);
        let to = checkout.to_str().unwrap();
        git(
            &self.step,
            dir,
            &["clone", "-q", "--depth", "1", &self.url, to],
        );
        let script = dir.join("publish.sh");
        fs::write(&script, &self.script).unwrap();
        let out = Command::new("bash")
            .args(["--noprofile", "--norc", "-eo", "pipefail"])
            .arg(&script)
            .current_dir(&checkout)
            .env("GIT_CONFIG_GLOBAL", dir.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", dir)
            .env("RUNNER_TEMP", dir.join("runner-temp"))
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_REPOSITORY", "kawadeomkar/duscope")
            .env("GITHUB_RUN_ID", run)
            .env("GITHUB_ACTIONS", "true")
            .env("PYTHON", python())
            .output()
            .unwrap();
        succeeded(&out, "the publish step")
    }
}

#[test]
fn p0_bench_02_publish_commits_the_result_files_to_bench_results() {
    let origin = Origin::new();
    let main_before = origin.query(&["rev-parse", "main"]);
    // A published file is the file as measured, with the run the publish
    // step adds to it.
    let shown = |name: &str| -> Value {
        let mut file: Value =
            serde_json::from_str(&origin.query(&["show", &format!("bench-results:{name}")]))
                .unwrap();
        assert!(file["github_run"]["id"].is_u64(), "{file}");
        file.as_object_mut().unwrap().remove("github_run");
        file
    };

    // The first run creates the branch with its README and both files, each
    // named by its date and its run (P5-BENCH-09a).
    origin.publish(&[
        ("2026-10-25-macos.json", "{\"m\": 1}\n"),
        ("2026-10-25-linux.json", "{\"l\": 1}\n"),
    ]);
    assert_eq!(
        origin.query(&["ls-tree", "--name-only", "bench-results"]),
        "2026-10-25-linux-100.json\n2026-10-25-macos-100.json\nREADME.md\n"
    );
    assert_eq!(
        origin.query(&["rev-list", "--count", "bench-results"]),
        "1\n",
        "a branch of its own history"
    );
    assert_eq!(shown("2026-10-25-macos-100.json"), json!({"m": 1}));
    assert_eq!(shown("2026-10-25-linux-100.json"), json!({"l": 1}));
    let message = origin.query(&["log", "-1", "--format=%B", "bench-results"]);
    assert!(message.contains("2026-10-25-macos-100.json"), "{message}");
    assert!(
        message.contains("https://github.com/kawadeomkar/duscope/actions/runs/100"),
        "{message}"
    );

    // The next night adds its file on top; a second run on that date adds
    // its own beside it.
    origin.publish_run("101", &[("2026-10-26-macos.json", "{\"m\": 2}\n")]);
    origin.publish_run("102", &[("2026-10-26-macos.json", "{\"m\": 3}\n")]);
    assert_eq!(
        origin.query(&["ls-tree", "--name-only", "bench-results"]),
        "2026-10-25-linux-100.json\n2026-10-25-macos-100.json\n\
         2026-10-26-macos-101.json\n2026-10-26-macos-102.json\nREADME.md\n"
    );
    assert_eq!(
        origin.query(&["rev-list", "--count", "bench-results"]),
        "3\n"
    );
    assert_eq!(shown("2026-10-26-macos-101.json"), json!({"m": 2}));
    assert_eq!(shown("2026-10-26-macos-102.json"), json!({"m": 3}));

    // Publishing what is there already, or nothing, commits nothing.
    let stdout = origin.publish_run("102", &[("2026-10-26-macos.json", "{\"m\": 3}\n")]);
    assert!(stdout.contains("already on bench-results"), "{stdout}");
    let stdout = origin.publish(&[]);
    assert!(stdout.contains("no result file to publish"), "{stdout}");
    assert_eq!(
        origin.query(&["rev-list", "--count", "bench-results"]),
        "3\n"
    );
    assert_eq!(
        origin.query(&["rev-parse", "main"]),
        main_before,
        "main is never touched"
    );
}

/// P5-BENCH-09B: the branch's README says what the publish step writes now:
/// a run renews it when its text differs from the workflow's, in the commit
/// that adds the run's files, and leaves it alone when it does not.
#[test]
fn p5_bench_09b_publish_renews_the_branchs_readme() {
    let origin = Origin::new();
    let readme = || origin.query(&["show", "bench-results:README.md"]);
    // The branch as an older workflow left it.
    let (step, work) = (&origin.step, origin.step.dir.join("work"));
    git(step, &work, &["switch", "-q", "--orphan", "bench-results"]);
    fs::write(
        work.join("README.md"),
        "one `<date>-<platform>.json` per\nrunner and day\n",
    )
    .unwrap();
    git(step, &work, &["add", "README.md"]);
    git(step, &work, &["commit", "-q", "-m", "an older README"]);
    git(step, &work, &["push", "-q", &origin.url, "bench-results"]);
    let count = || origin.query(&["rev-list", "--count", "bench-results"]);

    origin.publish_run("100", &[("2026-10-25-linux.json", "{\"l\": 1}\n")]);
    let renewed = readme();
    assert!(
        renewed.contains("one `<date>-<platform>-<run id>.json`"),
        "{renewed}"
    );
    assert!(!renewed.contains("runner and day"), "{renewed}");
    assert_eq!(count(), "2\n");
    let changed =
        |rev: &str| origin.query(&["diff-tree", "--no-commit-id", "--name-only", "-r", rev]);
    assert_eq!(
        changed("bench-results"),
        "2026-10-25-linux-100.json\nREADME.md\n"
    );

    origin.publish_run("101", &[("2026-10-26-linux.json", "{\"l\": 2}\n")]);
    assert_eq!(readme(), renewed);
    assert_eq!(changed("bench-results"), "2026-10-26-linux-101.json\n");
}

/// The interpreter `bench/run.sh` picks: `$PYTHON`, else `/usr/bin/python3`,
/// else `python3`.
fn python() -> OsString {
    std::env::var_os("PYTHON")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| {
            if Path::new("/usr/bin/python3").is_file() {
                "/usr/bin/python3".into()
            } else {
                "python3".into()
            }
        })
}

/// A Linux harness result of duscope started on `day`, at `p50` seconds on
/// warm T1, trimmed to what bench/compare.py reads.
fn harness_result(day: &str, p50: f64) -> String {
    json!({
        "schema_version": 1,
        "started_at": format!("{day}T16:00:00Z"),
        "platform": "linux",
        "subject": "duscope",
        "host": {"arch": "x86_64", "cpu": "a CPU", "logical_cpus": 10},
        "trees": [{"name": "T1", "digest": "d1"}],
        "results": [{"tree": "T1", "mode": "warm", "tool": "duscope", "paired_with": null, "p50_s": p50}],
    })
    .to_string()
}

/// P5-BENCH-09a: each published file is named by its date and its workflow
/// run, so that a second run on the same date adds its own beside the
/// first's, and records the run it came from; the step names the commit of
/// bench-results that holds them, which a gate line cites.
#[test]
fn p5_bench_09_publish_names_each_file_by_its_run_and_records_the_run() {
    let origin = Origin::new();
    origin.publish_run("100", &[("2026-10-26-macos.json", "{\"m\": 2}\n")]);
    let stdout = origin.publish_run(
        "101",
        &[
            ("2026-10-26-macos.json", "{\"m\": 3}\n"),
            ("2026-10-26-macos-index.json", "{\"i\": 1}\n"),
        ],
    );
    assert_eq!(
        origin.query(&["ls-tree", "--name-only", "bench-results"]),
        "2026-10-26-macos-100.json\n2026-10-26-macos-101.json\n\
         2026-10-26-macos-index-101.json\nREADME.md\n"
    );
    for (name, key, value, run) in [
        ("2026-10-26-macos-100.json", "m", 2, 100),
        ("2026-10-26-macos-101.json", "m", 3, 101),
        ("2026-10-26-macos-index-101.json", "i", 1, 101),
    ] {
        let file: Value =
            serde_json::from_str(&origin.query(&["show", &format!("bench-results:{name}")]))
                .unwrap();
        assert_eq!(file[key], value, "{name}: {file}");
        assert_eq!(file["github_run"]["id"], run, "{name}: {file}");
        assert_eq!(
            file["github_run"]["url"],
            format!("https://github.com/kawadeomkar/duscope/actions/runs/{run}"),
            "{name}: {file}"
        );
    }
    let head = origin.query(&["rev-parse", "bench-results"]);
    assert!(
        stdout.contains(&format!("bench-results at {}", head.trim())),
        "{stdout}"
    );
    // The same run publishing again commits nothing.
    let stdout = origin.publish_run("101", &[("2026-10-26-macos.json", "{\"m\": 3}\n")]);
    assert!(stdout.contains("already on bench-results"), "{stdout}");
}

/// P5-BENCH-09a: the publish step compares each harness result with the
/// results on bench-results (bench/compare.py) and turns a regression, and
/// each gate line of the index and redraw files that fails, into a warning
/// on the run; neither fails the job.
#[test]
fn p5_bench_09_publish_compares_each_result_and_warns_of_failing_gates() {
    let origin = Origin::new();
    for (i, day) in [
        "2026-11-01",
        "2026-11-02",
        "2026-11-03",
        "2026-11-04",
        "2026-11-05",
    ]
    .iter()
    .enumerate()
    {
        let stdout = origin.publish_run(
            &format!("{}", 200 + i),
            &[(&format!("{day}-linux.json"), &harness_result(day, 1.0))],
        );
        assert!(!stdout.contains("::warning"), "{stdout}");
    }
    let index = json!({
        "schema_version": 1, "kind": "index", "platform": "linux",
        "gates": [
            {"name": "top_p50_ms", "op": "<=", "limit": 50.0, "value": 3.4, "holds": true},
            {"name": "by_type_p50_ms", "op": "<=", "limit": 50.0, "value": 67.464, "holds": false},
        ],
    })
    .to_string();
    let stdout = origin.publish_run(
        "300",
        &[
            ("2026-11-06-linux.json", &harness_result("2026-11-06", 2.0)),
            ("2026-11-06-linux-index.json", &index),
        ],
    );
    assert!(
        stdout.contains("::warning title=bench-regression::T1 warm duscope: p50 2.000 s"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "::warning title=nightly-bench::2026-11-06-linux-index-300.json: \
             gate by_type_p50_ms <= 50.0: 67.464 FAILS"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("top_p50_ms"), "{stdout}");
    assert!(!stdout.contains("::error"), "{stdout}");
}

/// P5-BENCH-09B: ci.yml's `bench-regression` holds a result to the newest
/// five on main, which steps of 14% each pass, and to the oldest five of
/// those it fetched: beyond 30% of them it prints one warning on the run,
/// whatever number of figures drifted, and the job's verdict stays the
/// first comparison's.
#[test]
fn p5_bench_09b_a_drift_on_main_is_a_warning() {
    let script = job(&jobs(&read(".github/workflows/ci.yml")), "bench-regression")
        .step_script("Compare with main");
    let step = Step::new();
    // The step's `python3` is the runner's; here, the one the tests use.
    step.stub("python3", "#!/usr/bin/env bash\nexec \"$PYTHON\" \"$@\"\n");
    let checkout = checkout_with_a_stub_harness(&step);
    // The second measurement of a first beyond 15%.
    step.stub(
        "harness-stub",
        "#!/usr/bin/env bash\necho \"$STUB_DIR/again.json\"\n",
    );
    fs::copy(
        step.dir.join("bin/harness-stub"),
        checkout.join("bench/run.sh"),
    )
    .unwrap();
    let python = python();
    // duscope and diskus on T1, the ratio with them: a slower duscope
    // beside a steady diskus drifts on both figures.
    let result = |day: usize, p50: f64| {
        json!({
            "schema_version": 1, "platform": "linux", "subject": "duscope",
            "started_at": format!("2026-11-{day:02}T16:00:00Z"),
            "host": {"arch": "x86_64", "cpu": "a CPU", "logical_cpus": 4},
            "trees": [{"name": "T1", "digest": "d1"}],
            "results": [
                {"tree": "T1", "mode": "warm", "tool": "duscope", "paired_with": null, "p50_s": p50},
                {"tree": "T1", "mode": "warm", "tool": "diskus", "paired_with": "duscope", "p50_s": 1.0,
                 "subject_ratio_p50": p50},
            ],
        })
        .to_string()
    };
    // `main`'s results, oldest first, as `gh run download` leaves them: each
    // in its run's directory.
    let compare = |main: &[f64], first: f64, again: f64| -> (Option<i32>, Vec<String>) {
        let baselines = step.dir.join("runner-temp/baselines");
        let _ = fs::remove_dir_all(&baselines);
        for (i, p50) in main.iter().enumerate() {
            let run = baselines.join(format!("{}", 500 + i));
            fs::create_dir_all(&run).unwrap();
            fs::write(run.join("r.json"), result(1 + i, *p50)).unwrap();
        }
        step.answer("first.json", &result(28, first));
        step.answer("again.json", &result(28, again));
        let file = step.dir.join("first.json");
        let vars = [
            ("FILE", file.to_str().unwrap()),
            ("GITHUB_ACTIONS", "true"),
            ("PYTHON", python.to_str().unwrap()),
        ];
        let out = step.run(&script, &checkout, &vars);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let said = stdout
            .lines()
            .filter(|l| l.starts_with("::"))
            .map(str::to_owned)
            .collect();
        (out.status.code(), said)
    };
    let drift =
        "::warning title=bench-regression::slower than main's oldest results by more than 30%:%0A";

    // Three steps of 14%, five pushes each, and a fourth: +69% in all, and
    // each within 15% of the five before it.
    let creep: Vec<f64> = (0..4).flat_map(|step| [1.14_f64.powi(step); 5]).collect();
    let (code, said) = compare(&creep, 1.14_f64.powi(4), 0.0);
    assert_eq!(code, Some(0), "{said:?}");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with(drift), "{said:?}");
    for figure in [
        "T1 warm duscope: p50 1.689 s",
        "T1 warm duscope/diskus: ratio 1.689",
    ] {
        assert!(said[0].contains(figure), "{figure}: {said:?}");
    }
    assert!(
        said[0].contains("against the oldest 5, a median of 1.000 s (+68.9%)"),
        "{said:?}"
    );
    // Two steps are 30%, not beyond it; five results or fewer hold no older
    // ones to drift from.
    for (main, now) in [(&creep[..10], 1.14_f64.powi(2)), (&creep[..5], 1.1)] {
        assert_eq!(compare(main, now, 0.0), (Some(0), vec![]), "{now}");
    }
    // A regression fails the job as before, the drift read from the second
    // measurement, which decides.
    let (code, said) = compare(&creep, 2.0, 2.0);
    assert_eq!(code, Some(1), "{said:?}");
    assert!(
        said.iter()
            .any(|l| l.starts_with("::error title=bench-regression::")),
        "{said:?}"
    );
    assert_eq!(
        said.iter().filter(|l| l.starts_with(drift)).count(),
        1,
        "{said:?}"
    );
    let (code, said) = compare(&creep, 2.0, 1.1);
    assert_eq!(code, Some(0), "{said:?}");
    assert!(!said.iter().any(|l| l.starts_with(drift)), "{said:?}");
}

#[test]
fn p0_bench_02_compare_unit_tests() {
    let out = Command::new(python())
        .args([
            "-B",
            "-E",
            "-s",
            "-m",
            "unittest",
            "discover",
            "-s",
            "bench",
            "-p",
            "test_compare.py",
        ])
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bench/test_compare.py:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn p0_bench_02_runners_doc_covers_the_spec_topics() {
    let doc = read(RUNNERS_DOC);
    for topic in [
        "## The machines",
        "## The runner user",
        "## Disks and filesystems",
        "## Network",
        "## Security",
        "## Updates",
        "## When a runner is offline",
        "## Re-registering a runner",
        "BENCH_RUNNERS_TOKEN",
        "BENCH_HOME",
        "bench-macos",
        "bench-linux",
    ] {
        assert!(doc.contains(topic), "{RUNNERS_DOC} lacks `{topic}`");
    }
    // The runner reads `.path` as the value of PATH: a `PATH=` in front makes
    // the first entry, ~/.cargo/bin with hyperfine in it, a path that is not there.
    let path_line = doc
        .lines()
        .find(|l| l.trim_end().ends_with("> .path"))
        .expect("docs/runners.md writes the runner's .path");
    assert!(
        !path_line.contains("PATH="),
        "`.path` holds PATH's value, not a `PATH=` line: {path_line}"
    );
    // The sudo rules are bench/README.md's, which the cache drop relies on.
    let sudoers = |text: &str| -> Vec<String> {
        text.lines()
            .map(str::trim)
            .filter(|l| l.starts_with("runner ALL=(root) NOPASSWD:"))
            .map(str::to_owned)
            .collect()
    };
    let readme = sudoers(&read("bench/README.md"));
    assert_eq!(readme.len(), 2);
    assert_eq!(
        sudoers(&doc),
        readme,
        "{RUNNERS_DOC} and bench/README.md give different sudo rules"
    );
}
