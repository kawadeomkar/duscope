//! P0-CI-01: the shape of the CI workflow, and the settings checklist that makes
//! its jobs required checks.
//!
//! ci.yml is read as text, without a YAML crate: its jobs are the keys indented
//! by two spaces under the top-level `jobs:`, and job-level keys are indented by
//! four, which is how the file is written. These tests read files, and run one
//! step's script under bash with stub commands; they never run the duscope binary.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

const WORKFLOW: &str = ".github/workflows/ci.yml";
const RELEASE_WORKFLOW: &str = ".github/workflows/release.yml";
const NIGHTLY_BENCH_WORKFLOW: &str = ".github/workflows/nightly-bench.yml";
const SETTINGS: &str = "docs/github-settings.md";

/// The per-job budget recorded in ci.yml.
const JOB_BUDGET_MINUTES: u32 = 20;

/// The budget of `checks (macos-*)`, clippy and both test legs on one
/// runner (DEV-141's 30, raised to 60 when the two legs outgrew it).
const MACOS_CHECKS_BUDGET_MINUTES: u32 = 60;

/// The budget of `platform (macos-*)`, the macOS legs of the platform tests
/// (DEV-169's 30, raised to 45 when they outgrew it); its Linux legs keep
/// [`JOB_BUDGET_MINUTES`].
const MACOS_PLATFORM_BUDGET_MINUTES: u32 = 45;

/// `platform`'s `timeout-minutes`: its macOS legs' budget, else the job budget.
fn platform_timeout() -> String {
    format!(
        "${{{{ startsWith(matrix.os, 'macos-') && {MACOS_PLATFORM_BUDGET_MINUTES} || {JOB_BUDGET_MINUTES} }}}}"
    )
}

/// The required checks as branch protection names them: the job name with its
/// matrix values, as in the PUT of docs/github-settings.md. Every check a pull
/// request runs is required but the [`OPTIONAL_JOBS`]: each other job of
/// ci.yml, then the jobs of release.yml that are not [`TAG_ONLY_JOBS`].
const REQUIRED_CHECKS: &[&str] = &[
    "fmt",
    "checks (macos-15)",
    "clippy (ubuntu-24.04)",
    "clippy (ubuntu-24.04-arm)",
    "test (ubuntu-24.04, default)",
    "test (ubuntu-24.04-arm, default)",
    "test (ubuntu-24.04, locale)",
    "test (ubuntu-24.04-arm, locale)",
    "platform (macos-15)",
    "platform (ubuntu-24.04)",
    "platform (ubuntu-24.04-arm)",
    "bench-regression (macos-15)",
    "bench-regression (ubuntu-24.04)",
    "bench-regression (ubuntu-24.04-arm)",
    "msrv (pinned)",
    "msrv (stable)",
    "sqlite-crates-io",
    "deny",
    "fuzz-smoke (sql)",
    "fuzz-smoke (ncdu)",
    "fuzz-smoke (gdu)",
    "fuzz-smoke (gpscan)",
    "fuzz-smoke (args)",
    "fuzz-smoke (jsonrpc)",
    "fuzz-smoke (index_rows)",
    "mcp-conformance (ubuntu-24.04)",
    "mcp-conformance (macos-15)",
    "docs",
    "schemas",
    "size (macos-15)",
    "size (ubuntu-24.04)",
    "build-time",
    "repro",
    "pixels (macos-15)",
    "pixels (ubuntu-24.04)",
    "changelog",
    "size-comment",
    "verify-tag",
    "plan",
    "deb-assets",
    "deb (amd64)",
    "deb (arm64)",
    "deb-install (debian:12, amd64)",
    "deb-install (debian:12, arm64)",
    "deb-install (ubuntu:22.04, amd64)",
    "deb-install (ubuntu:22.04, arm64)",
];

/// Jobs of ci.yml that do not gate a merge: intel-mac builds on GitHub's
/// best-effort Intel macOS runner, on pushes to main, the schedule and a
/// dispatch; quick runs only on a pull request into another branch than main,
/// which no branch protection covers (DEV-73); mcp-smoke runs the three MCP
/// clients on a dispatch alone (P3-MCP-06).
const OPTIONAL_JOBS: &[&str] = &["intel-mac", "quick", "mcp-smoke"];

/// The jobs of release.yml that run only for a tag: pull requests report them
/// skipped, so they are not required.
const TAG_ONLY_JOBS: &[&str] = &[
    "build-local-artifacts",
    "build-global-artifacts",
    "host",
    "publish-crates",
    "homebrew",
    "announce",
];

/// The runners of the spec: the three first-class ones, macOS's on macos-15
/// and on macos-26 in the schedule's legs (P5-CI-01), and best-effort Intel
/// macOS.
const RUNNERS: &[&str] = &[
    "macos-15",
    "macos-26",
    "ubuntu-24.04",
    "ubuntu-24.04-arm",
    "macos-26-intel",
];

/// The justfile recipe each job runs, so CI and a developer's `just check` agree.
const RECIPES: &[(&str, &str)] = &[
    ("fmt", "fmt"),
    ("clippy", "clippy"),
    ("test", "test"),
    ("checks", "clippy"),
    ("checks", "test"),
    ("checks", "test-locale"),
    ("quick", "clippy"),
    ("quick", "test"),
    ("msrv", "test"),
    ("deny", "deny"),
    ("fuzz-smoke", "fuzz"),
    ("docs", "docs"),
    ("size", "size"),
    ("repro", "repro"),
    ("platform", "platform-tests"),
    ("pixels", "pixels"),
];

fn read(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The event whose checks branch protection reads.
const PULL_REQUEST: &str = "pull_request";

/// The entry of a job's matrix that adds its macos-26 leg on the schedule
/// alone (P5-CI-01): on any other event it is the macos-15 leg again, which
/// adds no job.
const SCHEDULE_ADDS_MACOS_26: &str =
    "- os: ${{ github.event_name == 'schedule' && 'macos-26' || 'macos-15' }}";

/// The jobs whose macOS leg the schedule runs on macos-26 too (P5-CI-01).
/// bench-regression has none: its baselines are the results of pushes to
/// main on its own runner label, and no push runs macos-26.
const SCHEDULE_MACOS_26_JOBS: &[&str] =
    &["checks", "platform", "pixels", "mcp-conformance", "size"];

/// The parts of the one expression ci.yml puts in a matrix,
/// `${{ github.event_name == 'E' && 'A' || 'B' }}`: A on the event E, B on
/// any other.
fn event_choice(value: &str) -> Option<(&str, &str, &str)> {
    let inner = value
        .strip_prefix("${{ github.event_name == '")?
        .strip_suffix("' }}")?;
    let (event, rest) = inner.split_once("' && '")?;
    let (then, otherwise) = rest.split_once("' || '")?;
    Some((event, then, otherwise))
}

/// A matrix value as GitHub reads it on `event`.
fn on_event(value: &str, event: &str) -> String {
    match event_choice(value) {
        Some((when, then, _)) if when == event => then.to_owned(),
        Some((_, _, otherwise)) => otherwise.to_owned(),
        None => value.to_owned(),
    }
}

struct Job {
    id: String,
    lines: Vec<String>,
}

impl Job {
    /// The `(key, value)` pairs of the job's `strategy.matrix`, from both the
    /// `key: [a, b]` and the `include: - key: value` forms; a value that
    /// depends on the event gives a pair for each of its values.
    fn matrix(&self) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        let mut indent = None;
        for line in &self.lines {
            let depth = line.len() - line.trim_start().len();
            match indent {
                None if line.trim() == "matrix:" => indent = Some(depth),
                Some(matrix) if depth > matrix => {
                    let entry = line.trim().trim_start_matches("- ");
                    if entry.starts_with('#') {
                        continue;
                    }
                    let Some((key, value)) = entry.split_once(':') else {
                        continue;
                    };
                    let value = value.split(" #").next().unwrap_or_default().trim();
                    for value in value.trim_matches(['[', ']']).split(',') {
                        let value = value.trim();
                        let (then, otherwise) = match event_choice(value) {
                            Some((_, then, otherwise)) => (then, otherwise),
                            None => (value, ""),
                        };
                        for value in [then, otherwise].into_iter().filter(|v| !v.is_empty()) {
                            pairs.push((key.trim().to_owned(), value.to_owned()));
                        }
                    }
                }
                Some(_) if !line.trim().is_empty() => indent = None,
                _ => {}
            }
        }
        pairs
    }

    /// The combinations of the job's `strategy.matrix` on a pull request.
    fn combinations(&self) -> Vec<BTreeMap<String, String>> {
        self.combinations_on(PULL_REQUEST)
    }

    /// The combinations of the job's `strategy.matrix` on `event`: the cross
    /// product of its `key: [a, b]` lists, with its `include:` entries
    /// (`- key: value` with the entry's other keys below) expanded as GitHub
    /// does; one empty combination without a matrix. Values lose their
    /// quotes, and a value that depends on the event is its value on `event`.
    fn combinations_on(&self, event: &str) -> Vec<BTreeMap<String, String>> {
        let mut lists: Vec<(String, Vec<String>)> = Vec::new();
        let mut include: Vec<BTreeMap<String, String>> = Vec::new();
        let mut matrix_depth = None;
        let mut include_depth = None;
        for line in &self.lines {
            let entry = line.trim();
            if entry.is_empty() || entry.starts_with('#') {
                continue;
            }
            let depth = line.len() - line.trim_start().len();
            let Some(matrix) = matrix_depth else {
                if entry == "matrix:" {
                    matrix_depth = Some(depth);
                }
                continue;
            };
            if depth <= matrix {
                break;
            }
            if entry == "include:" {
                include_depth = Some(depth);
                continue;
            }
            let (key, value) = entry.trim_start_matches("- ").split_once(':').unwrap();
            let value = value.split(" #").next().unwrap_or_default();
            let (key, value) = (key.trim().to_owned(), value.trim().to_owned());
            match include_depth {
                Some(d) if depth > d => {
                    if entry.starts_with("- ") {
                        include.push(BTreeMap::new());
                    }
                    let value = on_event(value.trim_matches('"'), event);
                    include.last_mut().unwrap().insert(key, value);
                }
                _ => {
                    let values = value
                        .trim_matches(['[', ']'])
                        .split(',')
                        .map(|v| on_event(v.trim().trim_matches('"'), event))
                        .filter(|v| !v.is_empty())
                        .collect();
                    lists.push((key, values));
                }
            }
        }
        if lists.is_empty() && !include.is_empty() {
            return include;
        }
        let mut combinations = vec![BTreeMap::new()];
        for (key, values) in &lists {
            let mut next = Vec::new();
            for combination in &combinations {
                for value in values {
                    let mut extended = combination.clone();
                    extended.insert(key.clone(), value.clone());
                    next.push(extended);
                }
            }
            combinations = next;
        }
        // An include entry beside lists adds its keys to every combination
        // whose list values it matches, or is a combination of its own when
        // it matches none.
        let crossed = combinations.len();
        for entry in include {
            let mut matched = false;
            for combination in &mut combinations[..crossed] {
                let fits = entry.iter().all(|(key, value)| {
                    lists.iter().all(|(listed, _)| listed != key)
                        || combination.get(key) == Some(value)
                });
                if fits {
                    combination.extend(entry.clone());
                    matched = true;
                }
            }
            if !matched {
                combinations.push(entry);
            }
        }
        combinations
    }

    /// The check names the job reports on a pull request.
    fn check_names(&self) -> Vec<String> {
        self.check_names_on(PULL_REQUEST)
    }

    /// The check names the job reports on `event`: its `name:` with each
    /// `${{ matrix.<key> }}` filled in, once per matrix combination. A job
    /// without a name and without a matrix reports its id.
    fn check_names_on(&self, event: &str) -> Vec<String> {
        let combinations = self.combinations_on(event);
        let template = match job_key(self, "name") {
            Some(name) => name.to_owned(),
            None if combinations.len() == 1 && combinations[0].is_empty() => self.id.clone(),
            None => panic!("job `{}` has no name: GitHub would make one up", self.id),
        };
        combinations
            .iter()
            .map(|combination| {
                let mut name = template.clone();
                for (key, value) in combination {
                    name = name.replace(&format!("${{{{ matrix.{key} }}}}"), value);
                }
                assert!(
                    !name.contains("${{"),
                    "job `{}`: `{name}` keeps an expression",
                    self.id
                );
                name
            })
            .collect()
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

/// The value of a job-level key (`    key: value`), if the job sets it.
fn job_key<'a>(job: &'a Job, key: &str) -> Option<&'a str> {
    let prefix = format!("    {key}:");
    job.lines
        .iter()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::trim)
}

fn required_job_ids() -> BTreeSet<&'static str> {
    REQUIRED_CHECKS
        .iter()
        .map(|check| check.split(" (").next().unwrap())
        .collect()
}

#[test]
fn p0_ci_01_spec_jobs_exist() {
    let ci: BTreeSet<String> = jobs(&read(WORKFLOW)).into_iter().map(|j| j.id).collect();
    let release: BTreeSet<String> = jobs(&read(RELEASE_WORKFLOW))
        .into_iter()
        .map(|j| j.id)
        .collect();
    let required = required_job_ids();
    for id in &required {
        assert!(
            ci.contains(*id) || release.contains(*id),
            "neither ci.yml nor release.yml has a `{id}` job"
        );
    }
    for id in OPTIONAL_JOBS {
        assert!(ci.contains(*id), "ci.yml has no `{id}` job: {ci:?}");
    }
    for id in TAG_ONLY_JOBS {
        assert!(
            release.contains(*id),
            "release.yml has no `{id}` job: {release:?}"
        );
    }
    let unclassified: Vec<&String> = ci
        .iter()
        .chain(&release)
        .filter(|id| {
            let id = id.as_str();
            !required.contains(id) && !OPTIONAL_JOBS.contains(&id) && !TAG_ONLY_JOBS.contains(&id)
        })
        .collect();
    assert!(
        unclassified.is_empty(),
        "jobs neither required (docs/github-settings.md), optional nor tag-only: {unclassified:?}"
    );
}

#[test]
fn p0_ci_01_every_job_has_a_timeout_within_the_budget() {
    let workflow = read(WORKFLOW);
    assert!(
        workflow.contains(&format!("{JOB_BUDGET_MINUTES} minutes per job")),
        "ci.yml records the {JOB_BUDGET_MINUTES}-minute per-job budget"
    );
    let jobs = jobs(&workflow);
    assert!(!jobs.is_empty(), "no jobs parsed from ci.yml");
    for job in &jobs {
        let timeout = job_key(job, "timeout-minutes")
            .unwrap_or_else(|| panic!("job `{}` has no timeout-minutes", job.id));
        if job.id == "platform" {
            // Per leg, which p0_ci_05_macos_platform_has_45_minutes_and_linux_20 reads.
            assert_eq!(timeout, platform_timeout(), "job `platform`");
            continue;
        }
        let minutes: u32 = timeout
            .parse()
            .unwrap_or_else(|e| panic!("job `{}`: timeout-minutes is not a number: {e}", job.id));
        let budget = if job.id == "checks" {
            MACOS_CHECKS_BUDGET_MINUTES
        } else {
            JOB_BUDGET_MINUTES
        };
        assert!(
            (1..=budget).contains(&minutes),
            "job `{}` has timeout-minutes {minutes}, over its {budget}-minute budget",
            job.id
        );
    }
}

/// DEV-169: the macOS leg of the platform tests has its own budget. They took
/// 28.5 of its 30 minutes on `main` and the job was cancelled saving its
/// cache, so it has 45; the Linux legs, at 4 to 10 minutes, keep 20.
#[test]
fn p0_ci_05_macos_platform_has_45_minutes_and_linux_20() {
    let workflow = read(WORKFLOW);
    let jobs = jobs(&workflow);
    let platform = jobs
        .iter()
        .find(|j| j.id == "platform")
        .expect("ci.yml has no `platform` job");
    assert_eq!(
        job_key(platform, "timeout-minutes"),
        Some(platform_timeout().as_str())
    );
    // The legs the expression names are the matrix's macOS runners.
    assert!(
        platform
            .lines
            .iter()
            .any(|line| line.trim() == "os: [macos-15, ubuntu-24.04, ubuntu-24.04-arm]"),
        "the platform matrix names macos-15"
    );
    assert!(
        workflow.contains(&format!(
            "`platform (macos-*)`, which has {MACOS_PLATFORM_BUDGET_MINUTES} (DEV-169)"
        )),
        "ci.yml's header records the leg's own budget"
    );
}

/// DEV-141: macOS's clippy and both test legs share one runner, so its
/// locale leg leaves out the fixture tree's timed rebuild, which reads no
/// locale, and the job has its own budget, [`MACOS_CHECKS_BUDGET_MINUTES`].
#[test]
fn p0_ci_01_macos_checks_has_its_budget_and_a_locale_leg_without_the_rebuild() {
    let workflow = read(WORKFLOW);
    let jobs = jobs(&workflow);
    let checks = jobs
        .iter()
        .find(|j| j.id == "checks")
        .expect("ci.yml has no `checks` job");
    assert_eq!(
        job_key(checks, "timeout-minutes"),
        Some(MACOS_CHECKS_BUDGET_MINUTES.to_string().as_str())
    );
    assert!(
        workflow.contains(&format!(
            "`checks (macos-*)`, which has {MACOS_CHECKS_BUDGET_MINUTES} (DEV-141)"
        )),
        "ci.yml's header records the job's own budget"
    );
    let locale = step_script(
        checks,
        "just test under TZ=America/Los_Angeles LC_ALL=fr_FR.UTF-8",
    );
    let commands: Vec<&str> = locale.lines().map(str::trim).collect();
    assert!(commands.contains(&"just test-locale"), "{locale}");
    assert!(!commands.contains(&"just test"), "{locale}");
    let justfile = read("justfile");
    let recipe: Vec<&str> = justfile
        .lines()
        .skip_while(|line| *line != "test-locale:")
        .skip(1)
        .take_while(|line| line.starts_with("    "))
        .map(str::trim)
        .collect();
    // The packages `just test` builds, so nothing is built again; the two
    // tests left out are the ones that time the fixture tree's rebuild.
    assert_eq!(
        recipe,
        [
            "cargo test --workspace -- --skip p0_test_01_tree_builds_and_reports_its_time \
          --skip p0_test_01_rebuild_lists_identically"
        ]
    );
    let fixture_build = read("crates/duscope-testkit/tests/fixture_build.rs");
    for skipped in [
        "p0_test_01_tree_builds_and_reports_its_time",
        "p0_test_01_rebuild_lists_identically",
    ] {
        assert!(
            fixture_build.contains(&format!("fn {skipped}()")),
            "the locale leg skips `{skipped}`, which fixture_build.rs no longer has"
        );
    }
}

#[test]
fn p0_ci_01_actions_are_pinned_to_a_full_commit_sha() {
    let mut count = 0;
    for (n, line) in read(WORKFLOW).lines().enumerate() {
        let Some((_, rest)) = line.split_once("uses:") else {
            continue;
        };
        let action = rest.split_whitespace().next().unwrap_or_default();
        if action.starts_with("./") || action.starts_with("docker://") {
            continue;
        }
        count += 1;
        let line_no = n + 1;
        let (_, sha) = action
            .split_once('@')
            .unwrap_or_else(|| panic!("ci.yml:{line_no}: `{action}` has no @ref"));
        assert!(
            sha.len() == 40
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "ci.yml:{line_no}: `{action}` is not pinned to a full commit SHA"
        );
        assert!(
            rest.contains("# v"),
            "ci.yml:{line_no}: `{action}` has no `# vX.Y.Z` version comment"
        );
    }
    assert!(count > 0, "no actions found in ci.yml");
}

#[test]
fn p0_ci_01_token_is_read_only_unless_a_job_widens_it() {
    let workflow = read(WORKFLOW);
    let top_level: Vec<&str> = workflow
        .lines()
        .skip_while(|line| *line != "permissions:")
        .skip(1)
        .take_while(|line| line.starts_with(' '))
        .collect();
    assert_eq!(
        top_level,
        ["  contents: read"],
        "the workflow-wide permissions are `contents: read` alone"
    );
    for job in jobs(&workflow) {
        let writes: Vec<&String> = job
            .lines
            .iter()
            // Block (`contents: write`) and flow (`{ contents: write }`) forms,
            // and `write-all`.
            .filter(|line| line.contains(": write") || line.contains("write-all"))
            .collect();
        if job.id == "size-comment" {
            assert_eq!(
                writes.iter().map(|l| l.trim()).collect::<Vec<_>>(),
                ["pull-requests: write"],
                "size-comment needs pull-requests: write and nothing more"
            );
        } else {
            assert!(
                writes.is_empty(),
                "job `{}` widens the token: {writes:?}",
                job.id
            );
        }
    }
}

#[test]
fn p0_ci_01_jobs_run_on_the_spec_runners() {
    for job in jobs(&read(WORKFLOW)) {
        let runs_on =
            job_key(&job, "runs-on").unwrap_or_else(|| panic!("job `{}` has no runs-on", job.id));
        if runs_on == "${{ matrix.os }}" {
            let oses: Vec<String> = job
                .matrix()
                .into_iter()
                .filter(|(key, _)| key == "os")
                .map(|(_, value)| value)
                .collect();
            assert!(!oses.is_empty(), "job `{}` has no matrix os values", job.id);
            for os in oses {
                assert!(
                    RUNNERS.contains(&os.as_str()),
                    "job `{}` runs on `{os}`",
                    job.id
                );
            }
        } else {
            assert!(
                RUNNERS.contains(&runs_on),
                "job `{}` runs on `{runs_on}`",
                job.id
            );
        }
    }
}

/// DEV-73: the full set runs where it decides a merge (a pull request into main
/// or labelled `full-ci`, a push, the schedule, a dispatch); a pull request into
/// another branch runs fmt, deny, changelog and quick alone, and intel-mac runs
/// on no pull request. release.yml's pull-request jobs after verify-tag hang off
/// `plan`, which takes the same scope.
#[test]
fn p0_ci_01_a_pull_request_into_another_branch_runs_the_quick_set() {
    const SCOPE: &str =
        "github.base_ref == 'main' || contains(github.event.pull_request.labels.*.name, 'full-ci')";
    let full = format!("github.event_name != 'pull_request' || {SCOPE}");
    for job in jobs(&read(WORKFLOW)) {
        let condition = job_key(&job, "if").unwrap_or_default();
        match job.id.as_str() {
            "fmt" | "deny" | "changelog" => assert!(
                !condition.contains("base_ref"),
                "job `{}` is one of the quick set: {condition}",
                job.id
            ),
            "quick" => assert_eq!(
                condition,
                "github.event_name == 'pull_request' && github.base_ref != 'main' \
                 && !contains(github.event.pull_request.labels.*.name, 'full-ci')"
            ),
            "intel-mac" => assert_eq!(condition, "github.event_name != 'pull_request'"),
            "mcp-smoke" => assert_eq!(condition, SMOKE_ONLY_ON),
            "size-comment" => assert!(condition.contains(&format!("&& ({SCOPE})")), "{condition}"),
            id => assert_eq!(condition, full, "job `{id}`"),
        }
    }
    let release = jobs(&read(RELEASE_WORKFLOW));
    let plan = release.iter().find(|job| job.id == "plan").unwrap();
    assert_eq!(job_key(plan, "if"), Some(full.as_str()));
    // A label reruns both workflows, so adding full-ci runs the full set.
    for workflow in [WORKFLOW, RELEASE_WORKFLOW] {
        assert!(
            read(workflow).contains("types: [opened, synchronize, reopened, labeled, unlabeled]"),
            "{workflow}"
        );
    }
}

#[test]
fn p0_ci_01_jobs_run_the_justfile_recipes() {
    let justfile = read("justfile");
    let jobs = jobs(&read(WORKFLOW));
    for (job_id, recipe) in RECIPES {
        assert!(
            justfile
                .lines()
                .any(|line| line.starts_with(&format!("{recipe}:"))
                    || line.starts_with(&format!("{recipe} "))),
            "the justfile has no `{recipe}` recipe"
        );
        let job = jobs
            .iter()
            .find(|job| job.id == *job_id)
            .unwrap_or_else(|| panic!("ci.yml has no `{job_id}` job"));
        let runs_recipe = job.lines.iter().any(|line| {
            let command = line
                .trim()
                .trim_start_matches("- ")
                .trim_start_matches("run: ");
            command == format!("just {recipe}")
                || command.starts_with(&format!("just {recipe} "))
                || command.contains(&format!("&& just {recipe}"))
        });
        assert!(runs_recipe, "job `{job_id}` does not run `just {recipe}`");
    }
}

#[test]
fn p0_ci_01_settings_require_exactly_the_required_checks() {
    let settings = read(SETTINGS);
    let contexts: BTreeSet<&str> = settings
        .lines()
        .filter_map(|line| line.split_once("\"context\": \"").map(|(_, rest)| rest))
        .filter_map(|rest| rest.split_once('"').map(|(context, _)| context))
        .collect();
    let expected: BTreeSet<&str> = REQUIRED_CHECKS.iter().copied().collect();
    assert_eq!(
        contexts, expected,
        "the branch-protection PUT in {SETTINGS}"
    );
    assert!(
        settings.contains("\"strict\": true"),
        "branches must be up to date before merging"
    );

    // The names the jobs a pull request runs report, from each job's `name:`
    // and matrix, are exactly the required checks: ci.yml's jobs but the
    // optional ones, and release.yml's but the tag-only ones.
    let release = jobs(&read(RELEASE_WORKFLOW));
    let reported: BTreeSet<String> = jobs(&read(WORKFLOW))
        .iter()
        .filter(|job| !OPTIONAL_JOBS.contains(&job.id.as_str()))
        .chain(
            release
                .iter()
                .filter(|job| !TAG_ONLY_JOBS.contains(&job.id.as_str())),
        )
        .flat_map(Job::check_names)
        .collect();
    let required: BTreeSet<String> = REQUIRED_CHECKS.iter().map(|&c| c.to_owned()).collect();
    assert_eq!(
        reported, required,
        "the check names pull requests report differ from the required checks"
    );
}

#[test]
fn p0_ci_01_check_names_come_from_the_name_and_matrix() {
    let workflow = "jobs:\n  test:\n    name: test (${{ matrix.os }}, ${{ matrix.leg }})\n    \
                    strategy:\n      matrix:\n        os: [a, b] # two\n        # comment\n        \
                    leg: [x, y]\n    runs-on: ${{ matrix.os }}\n  size:\n    name: size \
                    (${{ matrix.os }})\n    strategy:\n      matrix:\n        include:\n          \
                    - os: m\n            key: mac\n          - os: u\n            key: ubuntu\n    \
                    runs-on: ${{ matrix.os }}\n  fmt:\n    name: fmt\n    runs-on: u\n  \
                    install:\n    name: install (${{ matrix.image }}, ${{ matrix.arch }}, \
                    ${{ matrix.runner }})\n    strategy:\n      matrix:\n        \
                    image: [\"d:12\", u]\n        arch: [amd64, arm64]\n        include:\n          \
                    - arch: amd64\n            runner: x\n          - arch: arm64\n            \
                    runner: y\n          - arch: riscv\n            image: d:12\n            \
                    runner: z\n    runs-on: ${{ matrix.runner }}\n  plan:\n    runs-on: u\n";
    let names: Vec<Vec<String>> = jobs(workflow).iter().map(Job::check_names).collect();
    assert_eq!(
        names,
        [
            vec!["test (a, x)", "test (a, y)", "test (b, x)", "test (b, y)"],
            vec!["size (m)", "size (u)"],
            vec!["fmt"],
            // An include entry extends the combinations it matches, and one
            // that matches none is a combination of its own.
            vec![
                "install (d:12, amd64, x)",
                "install (d:12, arm64, y)",
                "install (u, amd64, x)",
                "install (u, arm64, y)",
                "install (d:12, riscv, z)",
            ],
            // A job without a name or a matrix reports its id.
            vec!["plan"],
        ]
    );
}

#[test]
fn p0_ci_01_settings_todos_carry_their_command_or_owner() {
    let settings = read(SETTINGS);
    let lines: Vec<&str> = settings.lines().collect();
    let mut items = 0;
    for (i, line) in lines.iter().enumerate() {
        let is_item = line.starts_with("- [x] ") || line.starts_with("- [ ] ");
        if !is_item {
            continue;
        }
        items += 1;
        if line.starts_with("- [x] ") {
            continue;
        }
        let item: Vec<&str> = lines[i..]
            .iter()
            .enumerate()
            .take_while(|(j, l)| *j == 0 || !(l.starts_with("- [") || l.starts_with('#')))
            .map(|(_, l)| *l)
            .collect();
        let item = item.join("\n");
        let has_command = item.contains("gh api ") || item.contains("gh label ");
        let has_owner = ["P0-REPO-03", "P0-CI-02"]
            .iter()
            .any(|id| item.contains(id))
            && !item.contains("```");
        assert!(
            has_command || has_owner,
            "to-do item without a command or an owning package:\n{item}"
        );
    }
    assert!(items > 0, "no checklist items in {SETTINGS}");
}

#[test]
fn p1_test_01_the_platform_job_runs_the_ignored_tests_as_root() {
    let jobs = jobs(&read(WORKFLOW));
    let job = |id: &str| {
        jobs.iter()
            .find(|j| j.id == id)
            .unwrap_or_else(|| panic!("ci.yml has no `{id}` job"))
            .lines
            .join("\n")
    };
    // The platform tests skip quietly unless asked for and run as root, so
    // the job is only worth something with all three: the recipe asks for
    // them by name, and the job runs each test binary under sudo.
    let platform = job("platform");
    assert!(
        platform.contains("_RUNNER=sudo -E"),
        "the platform job does not run the tests under sudo"
    );
    let justfile = read("justfile");
    let recipe: Vec<&str> = justfile
        .lines()
        .skip_while(|line| !line.starts_with("platform-tests:"))
        .skip(1)
        .take_while(|line| line.starts_with(' '))
        .collect();
    let recipe = recipe.join("\n");
    for needed in ["DUSCOPE_TEST_PLATFORM=1", "--release", "--ignored --exact"] {
        assert!(
            recipe.contains(needed),
            "just platform-tests lacks {needed:?}"
        );
    }
    // Baselines come from pushes to main only, and main keeps its result
    // whatever the comparison says.
    let bench = job("bench-regression");
    assert!(
        bench.contains("--event push"),
        "bench-regression takes pull requests' results"
    );
    assert!(
        bench.contains(
            "!cancelled() && github.event_name == 'push' && github.ref == 'refs/heads/main'"
        ),
        "bench-regression drops main's result when the comparison fails"
    );
}

#[test]
fn p1_test_01_the_platform_job_builds_the_tests_without_lto() {
    let jobs = jobs(&read(WORKFLOW));
    let platform = jobs
        .iter()
        .find(|j| j.id == "platform")
        .expect("ci.yml has no `platform` job");
    // Release's thin LTO and single codegen unit, over every test binary the
    // recipe builds, took the macOS job to its 20-minute budget; the tests
    // keep release's optimisation without them.
    for setting in [
        "      CARGO_PROFILE_RELEASE_LTO: \"off\"",
        "      CARGO_PROFILE_RELEASE_CODEGEN_UNITS: \"16\"",
    ] {
        assert!(
            platform.lines.iter().any(|line| line == setting),
            "the platform job does not set {}",
            setting.trim()
        );
    }
}

/// The `run: |` script of the step with this name in `job`, dedented.
fn step_script(job: &Job, name: &str) -> String {
    let mut lines = job
        .lines
        .iter()
        .skip_while(|line| line.trim() != format!("- name: {name}"))
        .skip(1);
    let run = lines
        .by_ref()
        .find(|line| line.trim() == "run: |")
        .unwrap_or_else(|| panic!("job `{}`: no `run: |` in step `{name}`", job.id));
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

#[test]
fn p0_ci_01_build_time_builds_again_before_failing() {
    let jobs = jobs(&read(WORKFLOW));
    let job = jobs.iter().find(|j| j.id == "build-time").unwrap();
    let script = step_script(job, "Cold cargo build --release");
    // cargo logs its arguments (and fails when asked); date hands out the
    // instants listed in `times`, one a call, so each build takes what the
    // case says.
    let stubs = [
        (
            "cargo",
            "#!/usr/bin/env bash\necho \"$*\" >> \"$STUB_DIR/cargo.log\"\n[[ -z ${CARGO_FAILS:-} ]]\n",
        ),
        (
            "date",
            "#!/usr/bin/env bash\nhead -n 1 \"$STUB_DIR/times\"\ntail -n +2 \"$STUB_DIR/times\" > \"$STUB_DIR/times.next\"\nmv \"$STUB_DIR/times.next\" \"$STUB_DIR/times\"\n",
        ),
    ];
    let build = "build --release --locked --offline -p duscope";
    // (start and end of each build, cargo fails, succeeds, cargo's calls)
    let cases: &[(&[&str], bool, bool, &[&str])] = &[
        (&["0", "50"], false, true, &[build]),
        (
            &["0", "70", "100", "150"],
            false,
            true,
            &[build, "clean", build],
        ),
        (
            &["0", "70", "100", "170"],
            false,
            false,
            &[build, "clean", build],
        ),
        (&["0", "50"], true, false, &[build]),
    ];
    for (times, cargo_fails, succeeds, calls) in cases {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        for (name, body) in stubs {
            let path = bin.join(name);
            fs::write(&path, body).unwrap();
            let mut mode = fs::metadata(&path).unwrap().permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o755);
            fs::set_permissions(&path, mode).unwrap();
        }
        fs::write(dir.join("times"), times.join("\n") + "\n").unwrap();
        fs::write(dir.join("step.sh"), &script).unwrap();
        let mut search = vec![bin];
        search.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        let mut step = std::process::Command::new("bash");
        step.args(["--noprofile", "--norc", "-eo", "pipefail"])
            .arg(dir.join("step.sh"))
            .current_dir(dir)
            .env("PATH", std::env::join_paths(search).unwrap())
            .env("STUB_DIR", dir)
            .env("BUILD_TIME_BUDGET_SECS", "63")
            .env("GITHUB_STEP_SUMMARY", dir.join("summary"));
        if *cargo_fails {
            step.env("CARGO_FAILS", "1");
        }
        let out = step.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.success(), *succeeds, "{times:?}\n{stdout}");
        let log = fs::read_to_string(dir.join("cargo.log")).unwrap_or_default();
        assert_eq!(log.lines().collect::<Vec<_>>(), *calls, "{times:?}");
        // A build over budget warns before the second; failing names both.
        let over = times.len() > 2;
        assert_eq!(
            stdout.contains("::warning title=build-time::"),
            over,
            "{stdout}"
        );
        assert_eq!(
            stdout.contains("::error title=build-time::"),
            over && !succeeds,
            "{stdout}"
        );
    }
}

/// The value of a key of the workflow's top-level `env`, unquoted.
fn workflow_env(workflow: &str, key: &str) -> Option<String> {
    let prefix = format!("  {key}:");
    workflow
        .lines()
        .skip_while(|line| line.trim_end() != "env:")
        .skip(1)
        .take_while(|line| line.starts_with(' ') || line.trim().is_empty())
        .find_map(|line| line.strip_prefix(&prefix))
        .map(|value| value.trim().trim_matches('"').to_owned())
}

/// P0-CI-03: the cold release build has one ceiling, 120 s, for every CPU
/// model of the shared runners, in place of a budget per model under 90 s.
/// No step sets a budget of its own; the summary names the model beside the
/// figure, a model never seen before included, without a notice.
#[test]
fn p0_ci_03_one_build_ceiling_of_120_s_for_every_cpu_model() {
    let workflow = read(WORKFLOW);
    assert_eq!(
        workflow_env(&workflow, "BUILD_TIME_BUDGET_SECS").as_deref(),
        Some("120"),
        "the build ceiling is 120 s"
    );
    assert!(
        !workflow.contains("BUILD_TIME_BUDGETS"),
        "a per-model budget table is back"
    );
    let jobs = jobs(&workflow);
    let job = jobs.iter().find(|j| j.id == "build-time").unwrap();
    assert!(
        !job.lines.iter().any(|line| line.contains("GITHUB_ENV")),
        "a build-time step sets a budget of its own"
    );
    assert!(step_script(job, "Cold cargo build --release").contains("$BUILD_TIME_BUDGET_SECS"));
    let script = step_script(job, "This machine's CPU model");
    for model in [
        "AMD EPYC 7763 64-Core Processor",
        "INTEL(R) XEON(R) PLATINUM 8573C",
        "Some Future CPU @ 9.99GHz",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let cpuinfo = dir.join("cpuinfo");
        let core = |n: u32| format!("processor\t: {n}\nmodel name\t: {model} \nflags\t\t: fpu\n\n");
        fs::write(&cpuinfo, core(0) + &core(1)).unwrap();
        fs::write(dir.join("step.sh"), &script).unwrap();
        let out = std::process::Command::new("bash")
            .args(["--noprofile", "--norc", "-eo", "pipefail"])
            .arg(dir.join("step.sh"))
            .env("BUILD_TIME_BUDGET_SECS", "120")
            .env("DUSCOPE_TEST_CPUINFO", &cpuinfo)
            .env("GITHUB_STEP_SUMMARY", dir.join("summary"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{model}: {out:?}");
        assert!(
            !String::from_utf8_lossy(&out.stdout).contains("::"),
            "{model}: {out:?}"
        );
        assert_eq!(
            fs::read_to_string(dir.join("summary")).unwrap(),
            format!("cold build on {model}, held to the 120 s ceiling\n")
        );
    }
}

/// P4-TUI-07: the `pixels` job builds the feature and runs its tests on both
/// first-class platforms, as every change builds and tests on both.
#[test]
fn p4_tui_07_the_pixels_job_runs_on_both_platforms() {
    let jobs = jobs(&read(WORKFLOW));
    let job = jobs
        .iter()
        .find(|job| job.id == "pixels")
        .expect("ci.yml has no `pixels` job");
    let runners: BTreeSet<String> = match job_key(job, "runs-on") {
        Some("${{ matrix.os }}") => job
            .matrix()
            .into_iter()
            .filter(|(key, _)| key == "os")
            .map(|(_, os)| os)
            .collect(),
        other => other.map(str::to_owned).into_iter().collect(),
    };
    for os in ["macos-15", "ubuntu-24.04"] {
        assert!(
            runners.contains(os),
            "the pixels job does not run on {os}: {runners:?}"
        );
    }
}

/// When `mcp-smoke` runs: a dispatch, never the schedule or a pull request,
/// until the vendor keys are set before 1.0.
const SMOKE_ONLY_ON: &str = "github.event_name == 'workflow_dispatch'";

/// The steps of `job`: each one's lines, from its `- ` on.
fn steps(job: &Job) -> Vec<Vec<&str>> {
    let mut steps: Vec<Vec<&str>> = Vec::new();
    let mut in_steps = false;
    for line in &job.lines {
        if line == "    steps:" {
            in_steps = true;
            continue;
        }
        if !in_steps {
            continue;
        }
        if line.starts_with("      - ") {
            steps.push(vec![line.as_str()]);
        } else if let Some(step) = steps.last_mut() {
            step.push(line.as_str());
        }
    }
    steps
}

/// The step of `job` named `name`, as its lines.
fn step<'j>(job: &'j Job, name: &str) -> Vec<&'j str> {
    steps(job)
        .into_iter()
        .find(|step| step[0].trim() == format!("- name: {name}"))
        .unwrap_or_else(|| panic!("job `{}` has no step `{name}`", job.id))
}

/// P3-MCP-06: rmcp's client against the binary, on both first-class
/// platforms, a required check on each.
#[test]
fn p3_mcp_06_mcp_conformance_runs_rmcps_client_against_the_binary_on_both_platforms() {
    let jobs = jobs(&read(WORKFLOW));
    let job = jobs
        .iter()
        .find(|job| job.id == "mcp-conformance")
        .expect("ci.yml has no `mcp-conformance` job");
    assert_eq!(job_key(job, "runs-on"), Some("${{ matrix.os }}"));
    let runners: BTreeSet<String> = runners_on(job, PULL_REQUEST).into_iter().collect();
    let expected: BTreeSet<String> = ["ubuntu-24.04", "macos-15"].map(str::to_owned).into();
    assert_eq!(runners, expected);
    for os in &expected {
        let check = format!("mcp-conformance ({os})");
        assert!(
            REQUIRED_CHECKS.contains(&check.as_str()),
            "{check} is not required"
        );
    }
    // The suite starts the binary beside its test executable: the build
    // comes first, then the crate's tests, rmcp's suite among them.
    let commands: Vec<&str> = job
        .lines
        .iter()
        .filter_map(|line| line.trim().strip_prefix("run: "))
        .collect();
    let at = |command: &str| {
        commands
            .iter()
            .position(|c| *c == command)
            .unwrap_or_else(|| panic!("mcp-conformance does not run `{command}`: {commands:?}"))
    };
    assert!(at("cargo build --locked -p duscope") < at("cargo test --locked -p duscope-mcp"));
    // The oracle's version goes to the log, as Cargo.lock resolves it.
    let oracle = step(job, "The conformance oracle").join("\n");
    assert!(
        oracle.contains("cargo tree --locked -p duscope-mcp --edges dev --invert rmcp"),
        "{oracle}"
    );
    assert!(oracle.contains("GITHUB_STEP_SUMMARY"), "{oracle}");
}

/// P3-MCP-06: the client smoke tests run where they cost nothing to a pull
/// request: on a dispatch, never required. The schedule waits for the vendor
/// keys, set before 1.0, so that a scheduled run does not fail every day
/// without them.
#[test]
fn p3_mcp_06_mcp_smoke_runs_on_a_dispatch_alone() {
    let workflow = read(WORKFLOW);
    let jobs = jobs(&workflow);
    let job = jobs
        .iter()
        .find(|job| job.id == "mcp-smoke")
        .expect("ci.yml has no `mcp-smoke` job");
    assert_eq!(job_key(job, "if"), Some(SMOKE_ONLY_ON));
    assert!(OPTIONAL_JOBS.contains(&"mcp-smoke"));
    assert!(
        REQUIRED_CHECKS
            .iter()
            .all(|check| !check.starts_with("mcp-smoke")),
        "mcp-smoke gates no merge"
    );
    assert!(
        workflow.contains("\n  workflow_dispatch:\n"),
        "ci.yml has no workflow_dispatch trigger"
    );
    // The logs are kept whatever failed, for the author to commit.
    let upload = steps(job)
        .into_iter()
        .find(|step| step[0].contains("actions/upload-artifact@"))
        .expect("mcp-smoke keeps no logs");
    let upload = upload.join("\n");
    assert!(upload.contains("if: ${{ !cancelled() }}"), "{upload}");
    assert!(upload.contains("name: mcp-smoke-logs"), "{upload}");
}

/// P3-MCP-06: each client's step runs its script with its own key, from
/// the repository secret of the name docs/RELEASING.md lists, and nothing
/// else in the workflow reads those secrets.
#[test]
fn p3_mcp_06_each_smoke_step_gets_its_own_key_alone() {
    const CLIENTS: [(&str, &str, &str); 3] = [
        ("Claude Code", "claude-code.sh", "ANTHROPIC_API_KEY"),
        ("Codex CLI", "codex.sh", "OPENAI_API_KEY"),
        ("Gemini CLI", "gemini.sh", "GEMINI_API_KEY"),
    ];
    let workflow = read(WORKFLOW);
    let jobs = jobs(&workflow);
    let job = jobs.iter().find(|job| job.id == "mcp-smoke").unwrap();
    assert!(
        job.lines.iter().all(|line| !line.starts_with("    env:")),
        "mcp-smoke sets job-wide variables"
    );
    let releasing = read("docs/RELEASING.md");
    for (name, script, key) in CLIENTS {
        let lines = step(job, name);
        let secrets: Vec<&str> = lines
            .iter()
            .filter(|line| line.contains("secrets."))
            .map(|line| line.trim())
            .collect();
        assert_eq!(
            secrets,
            [format!("{key}: ${{{{ secrets.{key} }}}}")],
            "{name}"
        );
        let run = lines
            .iter()
            .find_map(|line| line.trim().strip_prefix("run: "))
            .unwrap_or_else(|| panic!("step `{name}` runs nothing"));
        assert!(
            run.starts_with(&format!("crates/duscope-mcp/tests/smoke/{script} ")),
            "{run}"
        );
        assert!(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../crates/duscope-mcp/tests/smoke")
                .join(script)
                .is_file(),
            "{script}"
        );
        assert!(
            releasing.contains(&format!("`{key}`")),
            "docs/RELEASING.md lists no secret {key}"
        );
        assert_eq!(
            workflow.matches(&format!("secrets.{key}")).count(),
            1,
            "{key} is read outside its step"
        );
    }
}

/// P5-TEST-01: the coverage report, `cargo llvm-cov` over the workspace's
/// tests at the version the justfile pins, runs nightly on GitHub's runners
/// of both platforms, keeps its report as an artifact, and is no check: its
/// workflow runs on the schedule and a dispatch alone, and the settings
/// checklist says so.
#[test]
fn p5_test_01_coverage_runs_nightly_on_hosted_runners_and_is_no_check() {
    let workflow = read(NIGHTLY_BENCH_WORKFLOW);
    let triggers: Vec<&str> = workflow
        .lines()
        .skip_while(|line| *line != "on:")
        .skip(1)
        .take_while(|line| line.starts_with(' ') || line.trim().is_empty())
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|rest| !rest.starts_with([' ', '#']))
        .map(|rest| rest.trim_end_matches(':'))
        .collect();
    assert_eq!(triggers, ["schedule", "workflow_dispatch"]);
    let all = jobs(&workflow);
    let coverage = all
        .iter()
        .find(|job| job.id == "coverage")
        .expect("nightly-bench.yml has no `coverage` job");
    let names = coverage.check_names();
    assert_eq!(names, ["coverage (ubuntu-24.04)", "coverage (macos-26)"]);
    for name in &names {
        assert!(
            !REQUIRED_CHECKS.contains(&name.as_str()),
            "{name} is a required check"
        );
    }
    // GitHub's runners, never a bench runner, and a read-only token.
    assert_eq!(job_key(coverage, "runs-on"), Some("${{ matrix.os }}"));
    for combination in coverage.combinations() {
        let os = combination["os"].as_str();
        assert!(RUNNERS[..4].contains(&os), "coverage runs on {os}");
    }
    assert!(
        job_key(coverage, "timeout-minutes").is_some_and(|m| m.parse::<u32>().is_ok()),
        "coverage has no timeout"
    );
    let text = coverage.lines.join("\n");
    assert!(!text.contains(": write"), "coverage widens the token");
    assert!(!text.contains("secrets."), "coverage reads a secret");

    // The tool at the justfile's pin, read with the just ci.yml installs,
    // and the toolchain's llvm-tools.
    for needed in [
        "rustup component add llvm-tools-preview",
        "echo \"cargo_llvm_cov=$(just --evaluate cargo_llvm_cov_version)\" >> \"$GITHUB_OUTPUT\"",
        "tool: cargo-llvm-cov@${{ steps.pins.outputs.cargo_llvm_cov }}",
    ] {
        assert!(text.contains(needed), "coverage lacks `{needed}`");
    }
    assert!(read("justfile").contains("\ncargo_llvm_cov_version := \""));
    assert_eq!(
        workflow_env(&workflow, "JUST_VERSION"),
        workflow_env(&read(WORKFLOW), "JUST_VERSION")
    );

    // The workspace's tests, every one run, and the report kept whatever
    // they did, under a name publish's bench-* download leaves alone.
    let tests = step(coverage, "The workspace's tests under cargo llvm-cov").join("\n");
    assert!(
        tests.contains("cargo llvm-cov --workspace --locked --no-report --no-fail-fast"),
        "{tests}"
    );
    let report = step(coverage, "Write the report").join("\n");
    for format in [
        "--lcov",
        "--json --summary-only",
        "--html",
        "$GITHUB_STEP_SUMMARY",
    ] {
        assert!(report.contains(format), "the report lacks {format}");
    }
    assert!(report.contains("if: ${{ !cancelled() && steps.tests.outcome != 'skipped' }}"));
    let kept = step(coverage, "Keep the report").join("\n");
    assert!(kept.contains("uses: actions/upload-artifact@"), "{kept}");
    assert!(kept.contains("name: coverage-${{ matrix.os }}"), "{kept}");

    let settings = read(SETTINGS)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        settings.contains(
            "[nightly-bench.yml](../.github/workflows/nightly-bench.yml) and \
             [nightly-fuzz.yml](../.github/workflows/nightly-fuzz.yml), which run on their \
             schedules and a dispatch alone: among them `coverage`"
        ),
        "{SETTINGS} does not say the coverage job is no check"
    );
}

/// P5-TEST-07: one CI job runs the workspace's tests with cargo's target
/// directory outside the checkout, as a contributor's `CARGO_TARGET_DIR` may
/// put it: the nightly coverage job, no check, before its tests and its
/// report.
#[test]
fn p5_test_07_coverage_runs_the_tests_with_the_target_directory_outside_the_checkout() {
    let workflow = read(NIGHTLY_BENCH_WORKFLOW);
    let all = jobs(&workflow);
    let coverage = all
        .iter()
        .find(|job| job.id == "coverage")
        .expect("nightly-bench.yml has no `coverage` job");
    let names: Vec<String> = steps(coverage)
        .iter()
        .filter_map(|step| {
            step[0]
                .trim_start()
                .strip_prefix("- name: ")
                .map(str::to_owned)
        })
        .collect();
    let outside = "Put cargo's target directory outside the checkout";
    let at = |name: &str| {
        names
            .iter()
            .position(|n| n == name)
            .unwrap_or_else(|| panic!("coverage has no step `{name}`: {names:?}"))
    };
    assert!(at(outside) < at("The workspace's tests under cargo llvm-cov"));
    assert!(at(outside) < at("Write the report"));
    let text = step(coverage, outside).join("\n");
    assert!(
        text.contains(
            r#"run: echo "CARGO_TARGET_DIR=$(dirname "$GITHUB_WORKSPACE")/target" >> "$GITHUB_ENV""#
        ),
        "{text}"
    );
    // rust-cache, before it, restores and saves that directory, beside the
    // checkout, and not the checkout's own `target/`.
    let all_steps = steps(coverage);
    let index = |start: &str| {
        all_steps
            .iter()
            .position(|step| step[0].trim_start().starts_with(start))
            .unwrap_or_else(|| panic!("coverage has no step `{start}`"))
    };
    let cache = index("- uses: Swatinem/rust-cache@");
    assert!(cache < index(&format!("- name: {outside}")));
    let cache = all_steps[cache].join("\n");
    assert!(cache.contains(r#"workspaces: ". -> ../target""#), "{cache}");
    // No other step names a target directory of its own.
    let code: Vec<&str> = coverage
        .lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.starts_with('#'))
        .collect();
    let code = code.join("\n");
    assert_eq!(code.matches("CARGO_TARGET_DIR").count(), 1, "{code}");
    assert!(!code.contains("--target-dir"), "{code}");
}

/// The runner `job` starts on `event`, one for each matrix combination.
fn runners_on(job: &Job, event: &str) -> Vec<String> {
    let runs_on =
        job_key(job, "runs-on").unwrap_or_else(|| panic!("job `{}` has no runs-on", job.id));
    job.combinations_on(event)
        .into_iter()
        .map(|combination| match runs_on {
            "${{ matrix.os }}" => combination["os"].clone(),
            runner => runner.to_owned(),
        })
        .collect()
}

/// P5-CI-01: GitHub's macos-26 runners are short, and a required check that
/// no runner takes holds up every merge. No job a pull request or a push
/// runs is on macos-26: the required macOS checks run on macos-15, and the
/// size comment names that runner.
#[test]
fn p5_ci_01_pull_requests_and_pushes_run_nothing_on_macos_26() {
    let jobs = jobs(&read(WORKFLOW));
    for event in [PULL_REQUEST, "push"] {
        for job in &jobs {
            let runners = runners_on(job, event);
            assert!(
                !runners.iter().any(|runner| runner == "macos-26"),
                "job `{}` runs on macos-26 on a {event}: {runners:?}",
                job.id
            );
        }
    }
    let macos: Vec<&str> = REQUIRED_CHECKS
        .iter()
        .copied()
        .filter(|check| check.contains("(macos-"))
        .collect();
    assert_eq!(
        macos,
        [
            "checks (macos-15)",
            "platform (macos-15)",
            "bench-regression (macos-15)",
            "mcp-conformance (macos-15)",
            "size (macos-15)",
            "pixels (macos-15)",
        ]
    );
    let size_comment = jobs.iter().find(|job| job.id == "size-comment").unwrap();
    let script = step_script(size_comment, "Post or update the size comment");
    assert!(
        script.contains("| macos-15 | ${MACOS:-not reported} |"),
        "{script}"
    );
}

/// P5-CI-01: the schedule still runs the macOS jobs on macos-26, the newest
/// macOS, as one more leg of each but bench-regression, and none of those
/// legs is a required check. The schedule runs every leg a pull request runs
/// too, since the seven green days are judged on its run, and no leg twice.
#[test]
fn p5_ci_01_the_schedule_adds_macos_26_legs_that_no_merge_waits_for() {
    let jobs = jobs(&read(WORKFLOW));
    let mut added = BTreeSet::new();
    for job in &jobs {
        let on_pull_request = job.check_names_on(PULL_REQUEST);
        let on_schedule = job.check_names_on("schedule");
        for names in [&on_pull_request, &on_schedule] {
            let distinct: BTreeSet<&String> = names.iter().collect();
            assert_eq!(
                distinct.len(),
                names.len(),
                "job `{}` runs a leg twice: {names:?}",
                job.id
            );
        }
        for name in &on_pull_request {
            assert!(
                on_schedule.contains(name),
                "the schedule does not run {name}"
            );
        }
        added.extend(
            on_schedule
                .into_iter()
                .filter(|name| !on_pull_request.contains(name)),
        );
        let listed = SCHEDULE_MACOS_26_JOBS.contains(&job.id.as_str());
        let entries = job
            .lines
            .iter()
            .filter(|line| line.trim() == SCHEDULE_ADDS_MACOS_26)
            .count();
        assert_eq!(entries, usize::from(listed), "job `{}`", job.id);
        assert_eq!(
            runners_on(job, "schedule").contains(&"macos-26".to_owned()),
            listed,
            "job `{}`",
            job.id
        );
    }
    let expected: BTreeSet<String> = SCHEDULE_MACOS_26_JOBS
        .iter()
        .map(|id| format!("{id} (macos-26)"))
        .collect();
    assert_eq!(added, expected);
    for name in &added {
        assert!(
            !REQUIRED_CHECKS.contains(&name.as_str()),
            "{name} is a required check"
        );
    }
}

/// P5-CI-01: outside comments, ci.yml names macos-26 only in the schedule's
/// entries (and in intel-mac's macos-26-intel), so no artifact, timeout or
/// table of the jobs pull requests run still names it.
#[test]
fn p5_ci_01_only_the_schedules_entries_name_macos_26() {
    for (n, line) in read(WORKFLOW).lines().enumerate() {
        let code = line.trim();
        if code.starts_with('#') || !code.contains("macos-26") {
            continue;
        }
        assert!(
            code == SCHEDULE_ADDS_MACOS_26 || code == "runs-on: macos-26-intel",
            "ci.yml:{}: {code}",
            n + 1
        );
    }
}
