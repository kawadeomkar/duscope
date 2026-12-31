//! P4-TEST-01: the redraw budget's measurement. `bench/run.sh redraw`, whole,
//! on a pseudo-terminal, against the binary this test run built on a scaled
//! T2 (the numbers are a smoke tree's and mean nothing; the nightly job
//! measures T2); the first-time check against a frame that came late; and
//! the nightly workflow running it on both bench runners.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use duscope_testkit::TestEnv;
use serde_json::Value;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The interpreter `bench/run.sh` runs: `$PYTHON`, else the system's.
fn python() -> OsString {
    if let Some(python) = std::env::var_os("PYTHON").filter(|p| !p.is_empty()) {
        return python;
    }
    let system = Path::new("/usr/bin/python3");
    if system.is_file() {
        system.into()
    } else {
        "python3".into()
    }
}

/// Whether the views' first-time frames in `rows` are the three tables',
/// each once: as many first-time frames as tables, and the keys that drew
/// them those of the tables. The keys are compared as a set, not in order:
/// a frame that comes after `--frame-wait` is read by the next press, so one
/// slow frame moves a table's first frame to a later round (`3`, `4`, `2`),
/// which tells nothing about the classes.
fn views_first_time(rows: &[Value]) -> Result<(), String> {
    let row = rows
        .iter()
        .find(|row| row["kind"] == "views" && row["class"] == "recompute")
        .ok_or("no first-time row of the views")?;
    if row["first"] != 3 {
        return Err(format!("{} first-time frames, not 3: {row}", row["first"]));
    }
    let keys: Vec<&str> = row["keys"]
        .as_array()
        .ok_or_else(|| format!("no keys: {row}"))?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if keys.len() != 3
        || keys.into_iter().collect::<BTreeSet<_>>() != BTreeSet::from(["2", "3", "4"])
    {
        return Err(format!("not the three tables' first frames: {row}"));
    }
    Ok(())
}

#[test]
fn p4_test_01_the_redraw_measurement_runs_end_to_end() {
    let env = TestEnv::new();
    let scratch = env.tmp_dir();
    let out = env
        .command(repo_root().join("bench/run.sh"))
        .arg("redraw")
        .arg("--duscope")
        .arg(env.cmd().get_program())
        .args(["--trees", "T2", "--scale", "0.002", "--jobs", "1"])
        .args(["--rounds", "2", "--frame-wait", "1"])
        .arg("--trees-dir")
        .arg(scratch.join("trees"))
        .arg("--tools-dir")
        .arg(scratch.join("tools"))
        .arg("--results-dir")
        .arg(scratch.join("results"))
        .args(["--note", "smoke"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "exit {:?}: {stderr}",
        out.status.code()
    );
    let file = PathBuf::from(String::from_utf8(out.stdout.clone()).unwrap().trim());
    assert!(
        file.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with("-redraw-x0.002.json"),
        "{}",
        file.display()
    );
    let result: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(result["kind"], "redraw");
    assert_eq!(result["failures"], serde_json::json!([]), "{stderr}");
    assert_eq!(result["harness"]["note"], "smoke");
    assert_eq!(result["gates_tree"], "T2");
    let gates = result["gates"].as_array().unwrap();
    let lines: Vec<(&str, f64)> = gates
        .iter()
        .map(|gate| {
            if gate["name"] == "redraw_filter_max_ms" {
                // No kind measures the filter's first frame yet: not judged.
                assert!(gate["value"].is_null(), "{gate}");
                assert!(gate["holds"].is_null(), "{gate}");
            } else {
                assert!(gate["value"].is_number(), "{gate}");
                assert!(gate["holds"].is_boolean(), "{gate}");
            }
            (
                gate["name"].as_str().unwrap(),
                gate["limit"].as_f64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        lines,
        [
            ("redraw_p95_ms_at_120x40", 16.0),
            ("redraw_recompute_max_ms", 1000.0),
            ("redraw_filter_max_ms", 1500.0)
        ]
    );
    let rows = result["results"].as_array().unwrap();
    let kinds: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| {
            (
                row["kind"].as_str().unwrap(),
                row["class"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("move", "navigation"),
            ("descend", "navigation"),
            ("zoom", "navigation"),
            ("zoom", "recompute"),
            ("repaint", "recompute"),
            ("focus", "navigation"),
            ("views", "navigation"),
            ("views", "recompute"),
            ("filter", "navigation"),
            ("filter", "recompute"),
            ("resize", "recompute"),
        ]
    );
    for row in rows {
        assert!(row["samples"].as_u64().unwrap() > 0, "{row}");
        assert!(row["p95_ms"].is_number(), "{row}");
        assert!(row["max_ms"].is_number(), "{row}");
        assert!(row["over_limit"].is_u64(), "{row}");
    }
    // The first-time frames stand in rows of their own: each table once, and
    // every first zoom.
    let row = |kind: &str| {
        rows.iter()
            .find(|row| row["kind"] == kind && row["class"] == "recompute")
            .unwrap()
    };
    views_first_time(rows).unwrap();
    assert!(row("zoom")["first"].as_u64().unwrap() >= 1);
    assert_eq!(row("repaint")["first"], 0);
    // Every press is recorded in order, those that drew nothing too.
    let sessions = result["sessions"].as_array().unwrap();
    let played: Vec<(&str, usize)> = sessions
        .iter()
        .map(|session| {
            (
                session["kind"].as_str().unwrap(),
                session["presses"].as_array().unwrap().len(),
            )
        })
        .collect();
    assert_eq!(
        played,
        [
            ("move", 8),
            ("descend", 4),
            ("zoom", 6),
            ("repaint", 4),
            ("focus", 2),
            ("views", 12),
            ("filter", 20),
            ("resize", 4),
        ]
    );
}

/// `bench/redraw.py`'s rows of the views at `--rounds 2`, its twelve
/// presses answered by a stand-in viewer whose frame for press `late` comes
/// after the frame wait: that press reads nothing, and each later one the
/// frame of the press before it. One list of rows for each `late` from 0
/// (none late) to 12. Nothing waits.
const LATE_FRAME: &str = r#"
import json, sys
sys.path.insert(0, "bench")
import redraw

class Late:
    def __init__(self, late):
        self.late, self.count, self.unread = late, 0, []

    def press(self, key):
        self.unread.append((0.02 if key in redraw.TABLES else 0.002, 100))
        self.count += 1
        return (None, 0) if self.count == self.late else self.unread.pop(0)

keys = dict((kind, keys) for kind, _, keys in redraw.KEYS)["views"]
runs = [redraw.measure_keys(Late(late), "views", (), keys, 2) for late in range(13)]
print(json.dumps([redraw.rows_of("T2", "views", presses) for presses in runs]))
"#;

fn views_with_a_late_frame() -> Vec<Vec<Value>> {
    let out = Command::new(python())
        .args(["-B", "-I", "-c", LATE_FRAME])
        .current_dir(repo_root())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn p4_test_01_one_late_frame_keeps_the_first_time_check() {
    let runs = views_with_a_late_frame();
    let recompute = |rows: &[Value]| -> Value {
        rows.iter()
            .find(|r| r["class"] == "recompute")
            .unwrap()
            .clone()
    };
    // On time, the tables' first frames in the order they were pressed.
    views_first_time(&runs[0]).unwrap();
    assert_eq!(
        recompute(&runs[0])["keys"],
        serde_json::json!(["2", "3", "4"])
    );
    // One frame late, wherever it falls among the twelve presses: a table
    // whose first press drew nothing in time has its first frame in the next
    // round (the first `2` late: `3`, `4`, `2`), the same three, once each.
    for (late, rows) in runs.iter().enumerate() {
        views_first_time(rows).unwrap_or_else(|e| panic!("press {late} late: {e}"));
    }
    assert_eq!(
        recompute(&runs[1])["keys"],
        serde_json::json!(["3", "4", "2"])
    );
    // What the check refuses: a table with no first frame, or one counted
    // twice.
    let with = |first: u64, keys: Value| {
        let mut row = recompute(&runs[0]);
        row["first"] = first.into();
        row["keys"] = keys;
        views_first_time(&[row])
    };
    assert!(with(3, serde_json::json!(["2", "3", "4"])).is_ok());
    assert!(with(2, serde_json::json!(["2", "3"])).is_err());
    assert!(with(3, serde_json::json!(["2", "3", "3"])).is_err());
    assert!(with(4, serde_json::json!(["2", "3", "4", "4"])).is_err());
    assert!(with(3, serde_json::json!(["2", "3", "4", "4"])).is_err());
}

#[test]
fn p4_test_01_the_nightly_job_measures_the_redraw_on_both_runners() {
    let workflow =
        fs::read_to_string(repo_root().join(".github/workflows/nightly-bench.yml")).unwrap();
    assert_eq!(
        workflow.matches("bench/run.sh redraw --duscope").count(),
        2,
        "the redraw is measured on each bench runner"
    );
    for platform in ["macos", "linux"] {
        let artifact = format!("name: bench-{platform}-redraw");
        assert!(workflow.contains(&artifact), "{artifact}");
    }
    assert!(workflow.contains("caffeinate -is bench/run.sh redraw"));
    // The publish job takes every bench-* artifact to bench-results.
    assert!(workflow.contains("pattern: bench-*"));
}

/// The `if:` the redraw step runs under on each bench runner: every night
/// unless the run was cancelled or is a thread-count sweep.
const REDRAW_RUNS_IF: &str = "${{ !cancelled() && env.SWEEP != 'true' }}";

/// The steps of each job of a workflow, by the job's id: each step's lines,
/// from its `- ` on. A comment is no line of the workflow: a step commented
/// out is gone, and so is a commented line of a step's script.
fn job_steps(workflow: &str) -> Vec<(String, Vec<Vec<String>>)> {
    let mut jobs: Vec<(String, Vec<Vec<String>>)> = Vec::new();
    let (mut in_jobs, mut in_steps) = (false, false);
    for line in workflow.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') {
            in_jobs = line.trim_end() == "jobs:";
            continue;
        }
        if !in_jobs {
            continue;
        }
        if let Some(id) = line
            .strip_prefix("  ")
            .filter(|rest| !rest.starts_with(' '))
            .and_then(|rest| rest.trim_end().strip_suffix(':'))
        {
            jobs.push((id.to_owned(), Vec::new()));
            in_steps = false;
            continue;
        }
        let Some((_, steps)) = jobs.last_mut() else {
            continue;
        };
        if line.starts_with("    ") && !line.starts_with("     ") {
            in_steps = line.trim_end() == "    steps:";
            continue;
        }
        if !in_steps {
            continue;
        }
        if line.starts_with("      - ") {
            steps.push(vec![line.to_owned()]);
        } else if let Some(step) = steps.last_mut() {
            step.push(line.to_owned());
        }
    }
    jobs
}

/// The value of a step's key `key` written on one line (`name`, `if`), the
/// first line's `- ` read as the step's indent.
fn step_key<'s>(step: &'s [String], key: &str) -> Option<&'s str> {
    let head = format!("{key}:");
    step.iter().find_map(|line| {
        let line = line
            .trim_start()
            .strip_prefix("- ")
            .unwrap_or(line.trim_start());
        line.strip_prefix(&head).map(str::trim)
    })
}

/// A step's `run: |` script: the lines below that key, indented further.
fn step_script(step: &[String]) -> String {
    let mut lines = step.iter();
    let Some(run) = lines.by_ref().find(|line| line.trim() == "run: |") else {
        return String::new();
    };
    let indent = run.len() - run.trim_start().len();
    let mut script = String::new();
    for line in lines.take_while(|line| line.len() - line.trim_start().len() > indent) {
        script.push_str(line.trim());
        script.push('\n');
    }
    script
}

/// Whether `job` of `workflow` measures the redraw every night: one step
/// named `Redraw measurements`, run under [`REDRAW_RUNS_IF`], whose script
/// runs `bench/run.sh redraw` on T2 and T3.
fn redraw_step_runs(workflow: &str, job: &str) -> Result<(), String> {
    let jobs = job_steps(workflow);
    let (_, steps) = jobs
        .iter()
        .find(|(id, _)| id == job)
        .ok_or_else(|| format!("no job `{job}`"))?;
    let named: Vec<&Vec<String>> = steps
        .iter()
        .filter(|step| step_key(step, "name") == Some("Redraw measurements"))
        .collect();
    let [step] = named.as_slice() else {
        return Err(format!(
            "job `{job}`: {} steps named `Redraw measurements`, not one",
            named.len()
        ));
    };
    match step_key(step, "if") {
        Some(REDRAW_RUNS_IF) => {}
        other => return Err(format!("job `{job}`: the redraw step runs if {other:?}")),
    }
    let script = step_script(step);
    if !script.contains("bench/run.sh redraw ") || !script.contains("--trees T2,T3 ") {
        return Err(format!(
            "job `{job}`: the redraw step's script does not measure T2 and T3:\n{script}"
        ));
    }
    Ok(())
}

/// A change to a step: its lines (the `- name:` line first) in, their
/// stand-ins out.
type StepChange<'a> = &'a dyn Fn(&[&str]) -> Vec<String>;

/// `workflow` with the redraw step of `job` changed by `change`.
fn with_redraw_step(workflow: &str, job: &str, change: StepChange<'_>) -> String {
    let lines: Vec<&str> = workflow.lines().collect();
    let head = lines
        .iter()
        .position(|line| *line == format!("  {job}:"))
        .unwrap_or_else(|| panic!("no job `{job}`"));
    let start = head
        + lines[head..]
            .iter()
            .position(|line| line.trim() == "- name: Redraw measurements")
            .unwrap_or_else(|| panic!("job `{job}`: no redraw step"));
    let end = start
        + 1
        + lines[start + 1..]
            .iter()
            .position(|line| {
                line.starts_with("      - ") || (!line.is_empty() && !line.starts_with("       "))
            })
            .unwrap_or(lines.len() - start - 1);
    let mut out: Vec<String> = lines[..start].iter().map(|l| (*l).to_owned()).collect();
    out.extend(change(&lines[start..end]));
    out.extend(lines[end..].iter().map(|l| (*l).to_owned()));
    out.join("\n") + "\n"
}

#[test]
fn p5_tui_03_each_bench_runner_runs_the_redraw_step_every_night() {
    let workflow =
        fs::read_to_string(repo_root().join(".github/workflows/nightly-bench.yml")).unwrap();
    let runners = ["bench-macos", "bench-linux"];
    for job in runners {
        redraw_step_runs(&workflow, job).unwrap_or_else(|e| panic!("{e}"));
    }
    // What the check refuses, on either runner: the step deleted, commented
    // out, or under an `if:` that never runs. The other runner's step is
    // left as it is, and still passes.
    let deleted = |_: &[&str]| Vec::new();
    let commented = |step: &[&str]| {
        step.iter()
            .map(|line| format!("      # {}", line.trim_start()))
            .collect()
    };
    let never = |step: &[&str]| {
        step.iter()
            .map(|line| {
                if line.trim_start().starts_with("if: ") {
                    "        if: false".to_owned()
                } else {
                    (*line).to_owned()
                }
            })
            .collect()
    };
    let changes: [(&str, StepChange<'_>); 3] = [
        ("deleted", &deleted),
        ("commented out", &commented),
        ("if: false", &never),
    ];
    for job in runners {
        for (what, change) in changes {
            let broken = with_redraw_step(&workflow, job, change);
            assert_ne!(broken, workflow, "{what} in {job}: nothing changed");
            assert!(
                redraw_step_runs(&broken, job).is_err(),
                "the redraw step {what} in {job} passes"
            );
            for other in runners.iter().filter(|other| **other != job) {
                redraw_step_runs(&broken, other)
                    .unwrap_or_else(|e| panic!("{what} in {job} broke {other}: {e}"));
            }
        }
    }
}
