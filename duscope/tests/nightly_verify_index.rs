//! P5-TEST-08C: the index round trip's deeper pass, `just verify-index`,
//! runs every night on Linux and macOS: nightly-fuzz.yml's `verify-index`
//! job, one leg on each platform, whose step runs the recipe as it is, under
//! no condition that keeps it from running.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::PathBuf;

const NIGHTLY: &str = ".github/workflows/nightly-fuzz.yml";

/// The job that runs the pass, and its step.
const JOB: &str = "verify-index";
const STEP: &str = "just verify-index";

/// The runners it runs on: one of GitHub's for each platform.
const RUNNERS: [&str; 2] = ["ubuntu-24.04", "macos-26"];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// The lines of the job `id` of `workflow`, from its `  id:` line to the next
/// job's, without the comments and the blank lines. A comment is no line of
/// the workflow: a key or a step commented out is gone.
fn job<'w>(workflow: &'w str, id: &str) -> Option<Vec<&'w str>> {
    let mut lines = workflow
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .skip_while(|line| *line != "jobs:")
        .skip(1)
        .take_while(|line| line.starts_with(' '));
    let head = format!("  {id}:");
    lines.by_ref().find(|line| line.trim_end() == head)?;
    Some(lines.take_while(|line| line.starts_with("   ")).collect())
}

/// The value of the job-level key `key` written on one line, if the job
/// sets it.
fn key<'w>(job: &[&'w str], key: &str) -> Option<&'w str> {
    let head = format!("    {key}:");
    job.iter()
        .find_map(|line| line.strip_prefix(head.as_str()))
        .map(str::trim)
}

/// The steps of a job: each step's lines, from its `- ` on.
fn steps<'w>(job: &[&'w str]) -> Vec<Vec<&'w str>> {
    let mut steps: Vec<Vec<&str>> = Vec::new();
    let mut in_steps = false;
    for line in job {
        if line.starts_with("    ") && !line.starts_with("     ") {
            in_steps = line.trim_end() == "    steps:";
        } else if in_steps && line.starts_with("      - ") {
            steps.push(vec![line]);
        } else if in_steps && let Some(step) = steps.last_mut() {
            step.push(line);
        }
    }
    steps
}

/// The value of a step's key `key` written on one line, the first line's
/// `- ` read as the step's indent.
fn step_key<'w>(step: &[&'w str], key: &str) -> Option<&'w str> {
    let head = format!("{key}:");
    step.iter().find_map(|line| {
        let line = line.trim_start();
        let line = line.strip_prefix("- ").unwrap_or(line);
        line.strip_prefix(head.as_str()).map(str::trim)
    })
}

/// Whether `workflow` runs `just verify-index` on each of [`RUNNERS`] every
/// time it runs: its `verify-index` job, under no `if:` and failing the run
/// when the pass fails, has a leg on each runner and no other, and one step
/// that runs the recipe, as it is and under no `if:`.
fn runs_the_pass(workflow: &str) -> Result<(), String> {
    let job = job(workflow, JOB).ok_or_else(|| format!("no job `{JOB}`"))?;
    if let Some(condition) = key(&job, "if") {
        return Err(format!("the job runs only if {condition}"));
    }
    if let Some(value) = key(&job, "continue-on-error") {
        return Err(format!("the job's continue-on-error is {value}"));
    }
    if key(&job, "runs-on") != Some("${{ matrix.os }}") {
        return Err(format!("the job runs on {:?}", key(&job, "runs-on")));
    }
    let matrix: Vec<&str> = job
        .iter()
        .filter_map(|line| line.trim().strip_prefix("os: "))
        .collect();
    let want = format!("[{}]", RUNNERS.join(", "));
    if matrix != [want.as_str()] || job.iter().any(|line| line.trim() == "exclude:") {
        return Err(format!("the job's runners are {matrix:?}, not {want}"));
    }
    let steps = steps(&job);
    let named: Vec<&Vec<&str>> = steps
        .iter()
        .filter(|step| step_key(step, "name") == Some(STEP))
        .collect();
    let [step] = named.as_slice() else {
        return Err(format!("{} steps named `{STEP}`, not one", named.len()));
    };
    if step_key(step, "run") != Some(STEP) {
        return Err(format!("the step runs {:?}", step_key(step, "run")));
    }
    if let Some(condition) = step_key(step, "if") {
        return Err(format!("the step runs only if {condition}"));
    }
    if let Some(value) = step_key(step, "continue-on-error") {
        return Err(format!("the step's continue-on-error is {value}"));
    }
    Ok(())
}

/// `workflow` with its line `from` in the job [`JOB`], from its `  id:` line
/// to the next job's, made the lines `to` (none to delete it). The stress
/// job has the same runners' line.
fn with_line(workflow: &str, from: &str, to: &[&str]) -> String {
    let lines: Vec<&str> = workflow.lines().collect();
    let head = format!("  {JOB}:");
    let start = lines.iter().position(|line| *line == head).unwrap();
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.starts_with("  ") && !line.starts_with("   ") && line.ends_with(':'))
        .map_or(lines.len(), |next| start + 1 + next);
    let [at] = (start..end)
        .filter(|&at| lines[at] == from)
        .collect::<Vec<_>>()[..]
    else {
        panic!("the job {JOB} of {NIGHTLY} does not hold the line {from:?} once");
    };
    let mut out: Vec<&str> = lines[..at].to_vec();
    out.extend(to);
    out.extend(&lines[at + 1..]);
    out.join("\n") + "\n"
}

#[test]
fn p5_test_08c_the_nightly_run_verifies_the_index_on_linux_and_macos() {
    let workflow = fs::read_to_string(root().join(NIGHTLY)).unwrap();
    runs_the_pass(&workflow).unwrap_or_else(|e| panic!("{NIGHTLY}: {e}"));

    // It runs when the workflow runs: each night, or at a dispatch.
    let triggers: Vec<&str> = workflow
        .lines()
        .skip_while(|line| *line != "on:")
        .skip(1)
        .take_while(|line| line.starts_with(' '))
        .filter(|line| line.starts_with("  ") && !line.starts_with("   "))
        .map(str::trim)
        .collect();
    assert_eq!(
        triggers,
        ["schedule:", "workflow_dispatch:"],
        "its triggers"
    );

    // What the check refuses: the step deleted, commented out, under an
    // `if:` that never runs or running another command; the job under such
    // an `if:`, or its failure not failing the run; a runner left out.
    let step = [
        "      - name: just verify-index",
        "        run: just verify-index",
    ];
    let deleted = with_line(&with_line(&workflow, step[0], &[]), step[1], &[]);
    let commented = with_line(
        &with_line(&workflow, step[0], &["      # - name: just verify-index"]),
        step[1],
        &["      #   run: just verify-index"],
    );
    let never = with_line(&workflow, step[1], &[step[1], "        if: false"]);
    let another = with_line(&workflow, step[1], &["        run: just check"]);
    let ignored = with_line(
        &workflow,
        step[1],
        &[step[1], "        continue-on-error: true"],
    );
    let head = "  verify-index:";
    let job_never = with_line(&workflow, head, &[head, "    if: false"]);
    let job_ignored = with_line(&workflow, head, &[head, "    continue-on-error: true"]);
    let matrix = "        os: [ubuntu-24.04, macos-26]";
    let linux_alone = with_line(&workflow, matrix, &["        os: [ubuntu-24.04]"]);
    let macos_alone = with_line(&workflow, matrix, &["        os: [macos-26]"]);
    let macos_left_out = with_line(
        &workflow,
        matrix,
        &[matrix, "        exclude:", "          - os: macos-26"],
    );
    for (what, broken) in [
        ("the step deleted", deleted),
        ("the step commented out", commented),
        ("the step under `if: false`", never),
        ("the step running another recipe", another),
        ("the step's failure not failing the run", ignored),
        ("the job under `if: false`", job_never),
        ("the job's failure not failing the run", job_ignored),
        ("macOS dropped from the runners", linux_alone),
        ("Linux dropped from the runners", macos_alone),
        ("macOS excluded from the runners", macos_left_out),
    ] {
        assert_ne!(broken, workflow, "{what}: nothing changed");
        assert!(runs_the_pass(&broken).is_err(), "{what} passes");
    }
}
