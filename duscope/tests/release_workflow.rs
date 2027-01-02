//! P0-CI-02: the release pipeline. release.yml's shape (every job waits for
//! verify-tag, the token is widened only where a job needs it, actions are
//! pinned, the crates publish in dependency order), the cargo-dist
//! configuration, and the verify-tag step itself, run against throwaway
//! repositories with tags signed by throwaway keys; and where its builds run
//! cargo-auditable from (P5-SEC-01, DEV-229). P5-REL-01: verify-tag takes the
//! changelog `scripts/changelog.py assemble` makes for every tag form, holds a
//! patch to the sections a patch may hold, waits for open fuzz issues, and
//! counts published releases, not tags, for the newest. P5-REPO-03: and takes
//! the release commit alone, not one merged after it. P5-REPO-01A: the
//! `x86_64` macOS binary, cross-compiled on Apple silicon, runs under Rosetta 2
//! before its archive is attested.
//!
//! release.yml is read as text, as `ci_workflow.rs` reads ci.yml: jobs are the
//! keys indented by two spaces under `jobs:`, job-level keys by four. These
//! tests never run the duscope binary. The verify-tag test needs git (2.34 or
//! later, for SSH signatures), ssh-keygen, bash, jq and cargo on PATH, as the
//! release runner has them, and Python 3 for `scripts/changelog.py` (`$PYTHON`,
//! else `/usr/bin/python3`, else `python3` from PATH); its `gh` is a stub that
//! answers from files the test writes. The cargo-auditable path test needs just
//! and bash.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use cargo_metadata::{DependencyKind, MetadataCommand, Package};

const WORKFLOW: &str = ".github/workflows/release.yml";
const CI_WORKFLOW: &str = ".github/workflows/ci.yml";
const DIST_CONFIG: &str = "dist-workspace.toml";
const ALLOWED_SIGNERS: &str = ".github/allowed_signers";

/// The publish order of the spec (P0-CI-02).
const PUBLISH_ORDER: &[&str] = &[
    "duscope-walk",
    "duscope-core",
    "duscope-treemap",
    "duscope-tui",
    "duscope-mcp",
    "duscope",
];

/// The release targets of the spec (P0-CI-02).
const TARGETS: &[&str] = &[
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-musl",
    "x86_64-unknown-linux-musl",
];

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

    /// The jobs this job needs, in either `needs:` form.
    fn needs(&self) -> Vec<&str> {
        match self.key("needs") {
            Some("") => self.block("needs"),
            Some(one) => vec![one],
            None => Vec::new(),
        }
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
        .unwrap_or_else(|| panic!("release.yml has no job `{id}`"))
}

/// The value of a top-level `NAME: "value"` line under the workflow's `env:`.
fn workflow_env(workflow: &str, name: &str) -> Option<String> {
    workflow
        .lines()
        .skip_while(|line| *line != "env:")
        .take_while(|line| *line == "env:" || line.starts_with(' ') || line.is_empty())
        .find_map(|line| line.trim().strip_prefix(&format!("{name}:")))
        .map(|value| value.trim().trim_matches('"').to_owned())
}

#[test]
fn p0_ci_02_every_job_waits_for_verify_tag() {
    let jobs = jobs(&read(WORKFLOW));
    let needs: BTreeMap<&str, Vec<&str>> =
        jobs.iter().map(|j| (j.id.as_str(), j.needs())).collect();
    assert!(
        needs["verify-tag"].is_empty(),
        "verify-tag runs first and needs nothing"
    );
    assert!(
        needs["plan"].contains(&"verify-tag"),
        "plan, which every other job needs, needs verify-tag"
    );
    for job in &jobs {
        // Every job reaches verify-tag through its needs.
        let mut seen = BTreeSet::new();
        let mut queue = vec![job.id.as_str()];
        while let Some(id) = queue.pop() {
            if seen.insert(id) {
                queue.extend(needs.get(id).into_iter().flatten().copied());
            }
        }
        assert!(
            seen.contains("verify-tag"),
            "job `{}` does not wait for verify-tag",
            job.id
        );
        // always() runs a job even when a job it needs failed, so such a job
        // must require plan or host (both downstream of verify-tag) to have
        // succeeded.
        if let Some(condition) = job.key("if").filter(|c| c.contains("always()")) {
            assert!(
                ["plan", "host"]
                    .iter()
                    .any(|j| condition.contains(&format!("needs.{j}.result == 'success'"))),
                "job `{}` runs under always() without requiring plan or host: {condition}",
                job.id
            );
        }
        assert!(
            job.key("timeout-minutes")
                .is_some_and(|m| m.parse::<u32>().is_ok()),
            "job `{}` has no timeout-minutes",
            job.id
        );
    }
    let ids: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
    for id in [
        "build-local-artifacts",
        "host",
        "publish-crates",
        "announce",
    ] {
        assert!(ids.contains(&id), "release.yml has no job `{id}`");
    }
}

#[test]
fn p0_ci_02_token_is_widened_only_where_a_job_needs_it() {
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
    // host creates the GitHub Release; build-local-artifacts attests the
    // archives, and build-global-artifacts the installer, sha256.sum and the
    // packages (P5-REL-02: deb runs on pull requests, so it writes nothing).
    let expected: BTreeMap<&str, Vec<&str>> = [
        ("host", vec!["contents: write"]),
        (
            "build-local-artifacts",
            vec!["attestations: write", "id-token: write"],
        ),
        (
            "build-global-artifacts",
            vec!["attestations: write", "id-token: write"],
        ),
        // Trusted publishing to crates.io (DEV-22).
        ("publish-crates", vec!["id-token: write"]),
    ]
    .into();
    for job in jobs(&workflow) {
        let writes: Vec<&str> = job
            .lines
            .iter()
            .map(|line| line.trim())
            .filter(|line| line.ends_with(": write"))
            .collect();
        let want = expected.get(job.id.as_str()).cloned().unwrap_or_default();
        assert_eq!(
            writes, want,
            "job `{}` widens the token differently",
            job.id
        );
    }
}

#[test]
fn p0_ci_02_actions_are_pinned_to_a_full_commit_sha() {
    let workflow = read(WORKFLOW);
    let mut count = 0;
    for (n, line) in workflow.lines().enumerate() {
        let Some((_, rest)) = line.split_once("uses:") else {
            continue;
        };
        let action = rest.split_whitespace().next().unwrap_or_default();
        count += 1;
        let line_no = n + 1;
        let (_, sha) = action
            .split_once('@')
            .unwrap_or_else(|| panic!("release.yml:{line_no}: `{action}` has no @ref"));
        assert!(
            sha.len() == 40
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "release.yml:{line_no}: `{action}` is not pinned to a full commit SHA"
        );
        assert!(
            rest.contains("# v"),
            "release.yml:{line_no}: `{action}` has no `# vX.Y.Z` version comment"
        );
    }
    assert!(count > 0, "no actions found in release.yml");
    assert_eq!(
        workflow_env(&workflow, "JUST_VERSION"),
        workflow_env(&read(CI_WORKFLOW), "JUST_VERSION"),
        "release.yml installs the just that ci.yml pins"
    );
}

#[test]
fn p0_ci_02_crates_publish_in_dependency_order() {
    let jobs = jobs(&read(WORKFLOW));
    let publish = job(&jobs, "publish-crates");
    let script = publish.step_script("Publish to crates.io");
    let order: Vec<&str> = script
        .lines()
        .find_map(|line| line.trim().strip_prefix("for crate in "))
        .and_then(|rest| rest.strip_suffix("; do"))
        .expect("publish-crates has no `for crate in ...; do` loop")
        .split_whitespace()
        .collect();
    assert_eq!(order, PUBLISH_ORDER);
    assert!(
        publish.needs().contains(&"host"),
        "the crates publish after the GitHub Release"
    );

    let metadata = MetadataCommand::new()
        .manifest_path(root().join("Cargo.toml"))
        .no_deps()
        .exec()
        .unwrap();
    let is_published = |p: &Package| p.publish.as_ref().is_none_or(|r| !r.is_empty());
    let members: BTreeMap<&str, &Package> = metadata
        .workspace_packages()
        .into_iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    let published: BTreeSet<&str> = members
        .iter()
        .filter(|(_, p)| is_published(p))
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(
        order.iter().copied().collect::<BTreeSet<_>>(),
        published,
        "the loop publishes exactly the workspace crates without `publish = false`"
    );
    for (i, name) in order.iter().enumerate() {
        for dep in &members[name].dependencies {
            let earlier = &order[..i];
            if dep.kind != DependencyKind::Development && members.contains_key(dep.name.as_str()) {
                assert!(
                    earlier.contains(&dep.name.as_str()),
                    "{name} is published before its dependency {}",
                    dep.name
                );
            }
        }
    }
}

/// The value of `key = ...` in dist-workspace.toml, with a multi-line array
/// joined onto one line.
fn dist_value(config: &str, key: &str) -> Option<String> {
    let mut lines = config.lines();
    let first = lines.by_ref().find_map(|line| {
        line.strip_prefix(key)
            .and_then(|rest| rest.trim_start().strip_prefix('='))
    })?;
    let mut value = first.trim().to_owned();
    if value.starts_with('[') {
        for line in lines {
            if value.ends_with(']') {
                break;
            }
            value.push_str(line.trim());
        }
    }
    Some(value)
}

fn quoted(value: &str) -> Vec<&str> {
    value.split('"').skip(1).step_by(2).collect()
}

#[test]
fn p0_ci_02_dist_builds_the_spec_targets() {
    let config = read(DIST_CONFIG);
    let value = |key: &str| dist_value(&config, key).unwrap_or_else(|| panic!("no `{key}`"));
    assert_eq!(quoted(&value("targets")), TARGETS);
    assert_eq!(quoted(&value("installers")), ["shell"]);
    assert_eq!(value("github-attestations"), "true");
    assert_eq!(value("cargo-auditable"), "true");
    assert_eq!(quoted(&value("ci")), ["github"]);
    // release.yml is maintained by hand from dist's output.
    assert_eq!(quoted(&value("allow-dirty")), ["ci"]);
    // Each target has a runner, and the runners are the spec's.
    for target in TARGETS {
        let runner = dist_value(&config, target)
            .unwrap_or_else(|| panic!("no runner for {target} in [dist.github-custom-runners]"));
        let runner = quoted(&runner)[0].to_owned();
        assert!(
            ["macos-26", "ubuntu-24.04", "ubuntu-24.04-arm"].contains(&runner.as_str()),
            "{target} builds on {runner}"
        );
    }
}

#[test]
fn p0_ci_02_dist_installs_from_its_pinned_installer() {
    let workflow = read(WORKFLOW);
    let env = |name: &str| {
        workflow_env(&workflow, name).unwrap_or_else(|| panic!("release.yml sets no {name}"))
    };
    let (version, sha256) = (env("DIST_VERSION"), env("DIST_INSTALLER_SHA256"));
    assert!(
        sha256.len() == 64 && sha256.chars().all(|c| c.is_ascii_hexdigit()),
        "DIST_INSTALLER_SHA256 is not a SHA-256: {sha256}"
    );
    // One dist: the version dist-workspace.toml and the justfile name.
    let config = read(DIST_CONFIG);
    assert_eq!(
        quoted(&dist_value(&config, "cargo-dist-version").unwrap()),
        [version.as_str()]
    );
    assert!(
        read("justfile").contains(&format!("cargo_dist_version := \"{version}\"")),
        "the justfile pins another dist than {version}"
    );

    // Every job that installs dist checks the installer's SHA-256 before it
    // runs it; the installer checks the archive it downloads.
    let jobs = jobs(&workflow);
    let installing: Vec<&Job> = jobs
        .iter()
        .filter(|j| j.lines.iter().any(|l| l.trim() == "- name: Install dist"))
        .collect();
    assert_eq!(
        installing.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
        ["plan", "build-local-artifacts"]
    );
    for job in installing {
        let script = job.step_script("Install dist");
        let at = |needle: &str| {
            script.find(needle).unwrap_or_else(|| {
                panic!(
                    "job `{}`: Install dist has no `{needle}`:\n{script}",
                    job.id
                )
            })
        };
        at("/v$DIST_VERSION/cargo-dist-installer.sh");
        let check = at("$DIST_INSTALLER_SHA256");
        assert!(check < at("sha256sum -c"));
        assert!(
            at("sha256sum -c") < at("sh \"$installer\""),
            "job `{}` runs the installer before checking it",
            job.id
        );
    }
    assert!(
        !workflow.contains("cargo-dist-installer.sh | sh"),
        "release.yml pipes dist's installer into a shell unchecked"
    );
}

#[test]
fn p0_ci_02_publish_crates_outlasts_its_index_waits() {
    let jobs = jobs(&read(WORKFLOW));
    let publish = job(&jobs, "publish-crates");
    let timeout: u64 = publish
        .key("timeout-minutes")
        .and_then(|v| v.parse().ok())
        .unwrap();
    let script = publish.step_script("Publish to crates.io");
    let number_after = |prefix: &str, end: char| -> u64 {
        let rest = script
            .split(prefix)
            .nth(1)
            .unwrap_or_else(|| panic!("no `{prefix}`"));
        rest.split(end).next().unwrap().trim().parse().unwrap()
    };
    let (tries, pause) = (number_after("$(seq ", ')'), number_after("sleep ", ';'));
    // Each crate may wait for the index as long as its loop allows; the job
    // keeps as long again for cargo publish itself.
    let waits = PUBLISH_ORDER.len() as u64 * tries * pause;
    assert!(
        timeout * 60 >= 2 * waits,
        "publish-crates times out after {timeout} min; its index waits alone can take {} min",
        waits / 60
    );
}

#[test]
fn p0_ci_02_release_builds_use_the_repro_environment() {
    let jobs = jobs(&read(WORKFLOW));
    let build = job(&jobs, "build-local-artifacts");
    let position = |needle: &str| {
        build
            .lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("build-local-artifacts has no line with `{needle}`"))
    };
    let env_step = position("just repro-env target");
    assert!(
        build.lines[env_step].contains("$GITHUB_ENV"),
        "the repro environment goes into $GITHUB_ENV"
    );
    assert!(
        env_step < position("dist build"),
        "the repro environment is set before dist builds"
    );

    // `just repro` builds under the same recipe's output.
    let justfile = read("justfile");
    let repro: Vec<&str> = justfile
        .lines()
        .skip_while(|line| !line.starts_with("repro "))
        .skip(1)
        .take_while(|line| line.starts_with("    "))
        .collect();
    assert!(
        repro.iter().any(|line| line.contains("repro-env")),
        "`just repro` takes its environment from `just repro-env`"
    );

    // The dist profile is the release profile unchanged.
    let manifest = read("Cargo.toml");
    let profile: Vec<&str> = manifest
        .lines()
        .skip_while(|line| *line != "[profile.dist]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    assert_eq!(profile, ["inherits = \"release\""]);
}

/// cargo hashes the path of cargo-auditable, the workspace crates'
/// `RUSTC_WORKSPACE_WRAPPER`, into their `-C metadata`, so each job that builds a
/// release binary runs it from the justfile's `cargo_auditable_dir` and checks
/// that cargo will before it builds; `just repro-dist` checks too (DEV-229).
#[test]
fn p5_sec_01_release_builds_run_cargo_auditable_from_one_path() {
    let workflow = read(WORKFLOW);
    let justfile = read("justfile");
    let dir = justfile
        .lines()
        .find_map(|line| line.strip_prefix("cargo_auditable_dir := "))
        .map(|value| value.trim_matches('"').to_owned());
    assert!(
        dir.as_deref().is_some_and(|d| d.starts_with('/')),
        "{dir:?}"
    );
    assert_eq!(workflow_env(&workflow, "CARGO_AUDITABLE_DIR"), dir);

    let jobs = jobs(&workflow);
    for (id, build) in [
        ("build-local-artifacts", "dist build"),
        ("deb", "just deb "),
    ] {
        let job = job(&jobs, id);
        let position = |needle: &str| {
            job.lines
                .iter()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("{id} has no line with `{needle}`"))
        };
        let step = "Run cargo-auditable from the release's path";
        assert_eq!(
            job.step_script(step),
            "just auditable-path\necho \"$CARGO_AUDITABLE_DIR\" >> \"$GITHUB_PATH\"\n",
            "{id}"
        );
        let install = position("cargo-auditable@${{ env.CARGO_AUDITABLE_VERSION }}");
        let moved = position(&format!("- name: {step}"));
        let check = position("just auditable-path check");
        assert!(
            install < moved && moved < check && check < position(build),
            "{id}: cargo-auditable installed, moved, checked, then the build"
        );
    }

    let recipe: Vec<&str> = justfile
        .lines()
        .skip_while(|line| !line.starts_with("repro-dist "))
        .take_while(|line| !line.is_empty())
        .collect();
    let at = |needle: &str| {
        recipe
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("just repro-dist has no line with `{needle}`"))
    };
    assert!(
        at("auditable-path check") < at("cargo auditable build"),
        "just repro-dist checks cargo-auditable's path after it builds"
    );
}

/// `just auditable-path check` names the copy cargo would run, found as cargo
/// finds a subcommand (along `PATH`, after `$CARGO_HOME/bin` when `PATH` does
/// not name it), and fails unless that copy is the one at `cargo_auditable_dir`.
#[test]
fn p5_sec_01_auditable_path_check_names_the_copy_cargo_runs() {
    let just = tool("just", "just (CONTRIBUTING.md)");
    tool("bash", "bash (apt-get install bash)");
    let temp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(temp.path()).unwrap();
    let cargo_home = dir.join("cargo");
    let elsewhere = dir.join("elsewhere");
    let plant = |bin: &Path| {
        fs::create_dir_all(bin).unwrap();
        let copy = bin.join("cargo-auditable");
        fs::write(&copy, "#!/bin/sh\n").unwrap();
        let mut mode = fs::metadata(&copy).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o755);
        fs::set_permissions(&copy, mode).unwrap();
        copy
    };
    let cargo_bin = cargo_home.join("bin");
    let search = |dirs: &[&Path]| {
        let mut path = OsString::new();
        for dir in dirs {
            path.push(dir);
            path.push(":");
        }
        path.push(std::env::var_os("PATH").unwrap_or_default());
        path
    };
    let check = |path: &OsString| {
        let out = Command::new(&just)
            .arg("--justfile")
            .arg(root().join("justfile"))
            .args(["auditable-path", "check"])
            .env("CARGO_HOME", &cargo_home)
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(!out.status.success(), "the check passed: {out:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };

    let runs_from = |copy: &Path| format!("runs from {}, not ", copy.display());
    let on_path = plant(&elsewhere);
    let stderr = check(&search(&[&elsewhere]));
    assert!(stderr.contains(&runs_from(&on_path)), "{stderr}");
    let in_cargo_home = plant(&cargo_bin);
    let stderr = check(&search(&[&elsewhere]));
    assert!(
        stderr.contains(&runs_from(&in_cargo_home)),
        "$CARGO_HOME/bin, not on PATH, comes first: {stderr}"
    );
    let stderr = check(&search(&[&elsewhere, &cargo_bin]));
    assert!(
        stderr.contains(&runs_from(&on_path)),
        "$CARGO_HOME/bin on PATH takes its place there: {stderr}"
    );
}

/// The keys of `.github/allowed_signers`: `principal [options] type base64`.
fn allowed_signers() -> Vec<(String, String)> {
    let mut keys = Vec::new();
    for (n, line) in read(ALLOWED_SIGNERS).lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let at = fields
            .iter()
            .position(|f| f.starts_with("ssh-") || f.starts_with("ecdsa-") || f.starts_with("sk-"))
            .unwrap_or_else(|| panic!("allowed_signers:{}: no key type", n + 1));
        assert!(at >= 1, "allowed_signers:{}: no principal", n + 1);
        let blob = fields
            .get(at + 1)
            .unwrap_or_else(|| panic!("allowed_signers:{}: no key", n + 1));
        assert!(
            blob.len() > 40
                && blob
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)),
            "allowed_signers:{}: the key is not base64",
            n + 1
        );
        keys.push((fields[0].to_owned(), fields[at].to_owned()));
    }
    keys
}

#[test]
fn p0_ci_02_allowed_signers_lists_the_release_key() {
    let keys = allowed_signers();
    assert!(
        !keys.is_empty(),
        "{ALLOWED_SIGNERS} lists no key, so verify-tag would refuse every release tag"
    );
}

// --- verify-tag, run for real -------------------------------------------------

/// One throwaway release: an origin repository with a workspace on main, a
/// tag, and a clone checked out at the tag, as `actions/checkout` leaves it.
struct Sandbox {
    _temp: tempfile::TempDir,
    dir: PathBuf,
    vars: Vec<(OsString, OsString)>,
}

/// A release tag, good or departing from a good one in one way.
#[derive(Clone, Copy, PartialEq)]
enum Release {
    /// `v0.0.1`, signed by the listed key, on main, changelog assembled.
    Good,
    /// Another tag name on the good commit, signed by the listed key.
    Named(&'static str),
    /// Signed by a key that `allowed_signers` does not list.
    UnknownSigner,
    /// Annotated without a signature.
    Unsigned,
    /// A lightweight tag.
    Lightweight,
    /// On a commit of a side branch, never pushed, instead of main.
    OffMain,
    /// `tag`, signed, on a commit of the pushed branch `branch` that main
    /// does not have (main moves on after the branch leaves it), with the
    /// workspace at the tag's version: a release cut from a hotfix branch.
    Hotfix {
        tag: &'static str,
        branch: &'static str,
    },
    /// `v0.0.1` on `hotfix/v0.0.1` after main's `v0.1.0`, whose release is
    /// published: a patch of an older minor.
    Superseded,
    /// `v0.0.1` on `hotfix/v0.0.1` after main's tag `v0.1.0`, whose release
    /// is not a published one.
    Newer(Newer),
    /// `v0.0.1-rc.1` on main, with the workspace at that version.
    Prerelease,
    /// After tagging, main replaces the signer's key with another.
    Revoked,
    /// The changelog section still says Unreleased.
    Undated,
    /// A `changelog.d` fragment was left behind.
    Fragment,
    /// `v0.0.1` on an empty commit with this subject, on main after the
    /// release commit, as a pull request merged later with no fragment is.
    Later(&'static str),
    /// The tag of the last of `steps`, on main, its changelog made by
    /// `scripts/changelog.py assemble` of each step in turn, each from a
    /// fragment with one entry under each of `sections`.
    Assembled {
        steps: &'static [&'static str],
        sections: &'static [&'static str],
    },
    /// An issue labelled `fuzz` is open.
    FuzzOpen,
    /// `v0.0.1` as `Good`, but GitHub answers `Call` with `Answer`.
    GitHub(Call, Answer),
}

/// A call verify-tag makes to GitHub through `gh`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Call {
    /// The label `fuzz`, which must exist.
    Label,
    /// The open issues labelled `fuzz`.
    Issues,
    /// The repository's releases, every page.
    Releases,
}

impl Call {
    /// The stub's file for the call: `<name>.json`, and `<name>.fails`.
    fn name(self) -> &'static str {
        match self {
            Call::Label => "label",
            Call::Issues => "issues",
            Call::Releases => "releases",
        }
    }
}

/// An answer other than the one verify-tag expects.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Answer {
    /// `gh` exits 1, after printing GitHub's error, as for a missing label.
    Fails,
    /// Nothing, and exit 0.
    Empty,
    /// `null`.
    Null,
    /// A JSON object: GitHub's error, with exit 0.
    Object,
    /// Text that is not JSON.
    Text,
}

/// What became of the release of the newer tag `v0.1.0`.
#[derive(Clone, Copy, PartialEq)]
enum Newer {
    /// None was made: verify-tag refused the tag, or its run was abandoned.
    Unreleased,
    /// A draft, which only the repository's writers see.
    Draft,
    /// It was pulled: marked a pre-release (docs/RELEASING.md, Pulling a
    /// release).
    Pulled,
}

impl Release {
    fn tag(self) -> &'static str {
        match self {
            Release::Named(tag) | Release::Hotfix { tag, .. } => tag,
            Release::Prerelease => "v0.0.1-rc.1",
            Release::Assembled { steps, .. } => steps[steps.len() - 1],
            _ => "v0.0.1",
        }
    }

    /// The version of the workspace's published crate and of the changelog
    /// section: the tag's, but for `Named`, whose tag may name another.
    fn version(self) -> &'static str {
        match self {
            Release::Named(_) => "0.0.1",
            _ => &self.tag()[1..],
        }
    }

    /// The branch the tagged commit is on besides main's history, and
    /// pushed, if any.
    fn branch(self) -> Option<&'static str> {
        match self {
            Release::Hotfix { branch, .. } => Some(branch),
            Release::Superseded | Release::Newer(_) => Some("hotfix/v0.0.1"),
            _ => None,
        }
    }
}

/// The interpreter of `scripts/changelog.py`, as `changelog.rs` picks it:
/// `$PYTHON`, else `/usr/bin/python3`, else `python3` from `PATH`.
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

/// The tools a sandbox runs, each with how to get it, and git's oldest
/// version with SSH signatures.
const SANDBOX_TOOLS: &[(&str, &str)] = &[
    (
        "git",
        "git 2.34 or later (Xcode's command line tools; apt-get install git)",
    ),
    (
        "ssh-keygen",
        "the OpenSSH client (it ships with macOS; apt-get install openssh-client)",
    ),
    ("bash", "bash (apt-get install bash)"),
    (
        "jq",
        "jq (it ships with macOS 15 and later; apt-get install jq)",
    ),
    ("cargo", "rustup (CONTRIBUTING.md)"),
];
const GIT_SSH_SIGNING: (u32, u32) = (2, 34);

impl Sandbox {
    fn new() -> Sandbox {
        for (program, how) in SANDBOX_TOOLS {
            tool(program, how);
        }
        let version = Command::new("git").arg("--version").output().unwrap();
        let version = String::from_utf8_lossy(&version.stdout).into_owned();
        let numbers: Vec<u32> = version
            .split_whitespace()
            .nth(2)
            .unwrap_or_default()
            .split('.')
            .take(2)
            .filter_map(|n| n.parse().ok())
            .collect();
        assert!(
            numbers.len() == 2 && (numbers[0], numbers[1]) >= GIT_SSH_SIGNING,
            "install git 2.34 or later, for SSH signatures: this is {}",
            version.trim()
        );
        let temp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(temp.path()).unwrap();
        let home = dir.join("home");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(dir.join("runner-temp")).unwrap();
        // verify-tag's `gh`: the label fuzz, the repository's releases and
        // its open fuzz issues, from the files `verify` writes, for the three
        // calls it makes and no other. A call whose `.fails` file exists
        // prints its answer and exits 1, as `gh api` does on an HTTP error.
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        fs::write(
            &gh,
            format!(
                "#!/bin/sh\n\
                 case \"$*\" in\n\
                 \"api repos/owner/repo/labels/fuzz\") answer=label ;;\n\
                 \"api --paginate repos/owner/repo/releases?per_page=100\") answer=releases ;;\n\
                 \"issue list --repo owner/repo --state open --label fuzz --limit 100 --json number\") answer=issues ;;\n\
                 *) echo \"gh (sandbox): unexpected arguments: $*\" >&2; exit 2 ;;\n\
                 esac\n\
                 cat '{0}'/\"$answer\".json\n\
                 if [ -e '{0}'/\"$answer\".fails ]; then echo 'gh (sandbox): HTTP 404' >&2; exit 1; fi\n",
                dir.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        // No automatic maintenance: receive-pack would start a detached `git
        // maintenance run --auto` in origin.git that is still running when the
        // test clones it.
        fs::write(
            dir.join("gitconfig"),
            "[user]\n\tname = Release Test\n\temail = release-test@example.invalid\n\
             [init]\n\tdefaultBranch = main\n[advice]\n\tdetachedHead = false\n\
             [maintenance]\n\tauto = false\n[receive]\n\tautogc = false\n",
        )
        .unwrap();
        // HOME and the git configuration are private; cargo keeps its
        // toolchains, which rustup finds from these two variables.
        let real_home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        let rustup_home =
            std::env::var_os("RUSTUP_HOME").unwrap_or(real_home.join(".rustup").into());
        let cargo_home = std::env::var_os("CARGO_HOME").unwrap_or(real_home.join(".cargo").into());
        let vars = vec![
            ("HOME".into(), home.into()),
            ("GIT_CONFIG_GLOBAL".into(), dir.join("gitconfig").into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("RUSTUP_HOME".into(), rustup_home),
            ("CARGO_HOME".into(), cargo_home),
            ("CARGO_NET_OFFLINE".into(), "true".into()),
            ("RUNNER_TEMP".into(), dir.join("runner-temp").into()),
            ("GITHUB_OUTPUT".into(), dir.join("github-output").into()),
            ("GITHUB_REPOSITORY".into(), "owner/repo".into()),
            ("PATH".into(), path),
        ];
        Sandbox {
            _temp: temp,
            dir,
            vars,
        }
    }

    fn command(&self, program: &str, cwd: &Path) -> Command {
        let mut command = Command::new(program);
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
        ] {
            command.env_remove(name);
        }
        command.envs(self.vars.iter().cloned()).current_dir(cwd);
        command
    }

    fn run(&self, cwd: &Path, program: &str, args: &[&str]) -> String {
        let out = self.command(program, cwd).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{program} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        self.run(cwd, "git", args)
    }

    fn path(&self, name: &str) -> String {
        self.dir.join(name).to_str().unwrap().to_owned()
    }

    /// A new ed25519 key; returns the private key's path and the public key
    /// (type and base64, without the comment).
    fn key(&self, name: &str) -> (String, String) {
        let path = self.path(name);
        self.run(
            &self.dir,
            "ssh-keygen",
            &["-q", "-t", "ed25519", "-N", "", "-C", name, "-f", &path],
        );
        let public = fs::read_to_string(format!("{path}.pub")).unwrap();
        let public: Vec<&str> = public.split_whitespace().take(2).collect();
        (path, public.join(" "))
    }

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// Commits the release's workspace to main in `work`: a two-member
    /// workspace (the published crate at the release version, an unpublished
    /// one at another version, which verify-tag ignores), the changelog and
    /// `allowed_signers`, under the release commit's subject.
    fn commit_workspace(&self, work: &Path, release: Release, signers: &str) {
        let write = |name: &str, contents: &str| Sandbox::write(&work.join(name), contents);
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"probe\", \"kit\"]\nresolver = \"3\"\n",
        );
        let version = release.version();
        write(
            "probe/Cargo.toml",
            &format!("[package]\nname = \"probe\"\nversion = \"{version}\"\nedition = \"2024\"\n"),
        );
        write("probe/src/lib.rs", "");
        write(
            "kit/Cargo.toml",
            "[package]\nname = \"kit\"\nversion = \"9.9.9\"\nedition = \"2024\"\npublish = false\n",
        );
        write("kit/src/lib.rs", "");
        self.run(
            work,
            "cargo",
            &["generate-lockfile", "--offline", "--quiet"],
        );
        let date = if release == Release::Undated {
            "Unreleased"
        } else {
            "2026-10-25"
        };
        write("changelog.d/README.md", "The fragment format.\n");
        if let Release::Assembled { steps, sections } = release {
            // An earlier release, then each step's fragment assembled.
            write(
                "CHANGELOG.md",
                "# Changelog\n\n## [0.0.1] - 2026-10-25\n\n### Added\n\n- A probe.\n",
            );
            for (n, step) in steps.iter().enumerate() {
                let fragment = sections.iter().fold(String::new(), |text, section| {
                    text + &format!("### {section}\n\n- {section}, in {step}.\n\n")
                });
                write(&format!("changelog.d/P9-X-{n:02}.md"), &fragment);
                let out = Command::new(python())
                    .arg(root().join("scripts/changelog.py"))
                    .args(["assemble", step, "--date", "2026-10-25", "--root"])
                    .arg(work)
                    .env_remove("GITHUB_ACTIONS")
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "changelog.py assemble {step}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        } else {
            // A patch's section holds what a patch may: `v0.0.1` is one.
            write(
                "CHANGELOG.md",
                &format!("# Changelog\n\n## [{version}] - {date}\n\n### Fixed\n\n- A probe.\n"),
            );
        }
        if release == Release::Fragment {
            write("changelog.d/P9-X-01.md", "### Added\n\n- Late.\n");
        }
        write(".github/allowed_signers", signers);
        self.git(work, &["add", "-A"]);
        let subject = format!("REL: {} (#1)", release.tag());
        self.git(work, &["commit", "-q", "-m", &subject]);
    }

    /// Writes what the `gh` stub answers for `release`: the releases in two
    /// pages, as `gh api --paginate` prints them (an older release and one
    /// under a tag that names no version first), the open issues labelled
    /// fuzz, and the label.
    fn answer_for(&self, release: Release) {
        let newer = |draft: bool, prerelease: bool| {
            format!(r#"[{{"tag_name": "v0.1.0", "draft": {draft}, "prerelease": {prerelease}}}]"#)
        };
        let page = match release {
            Release::Superseded => newer(false, false),
            Release::Newer(Newer::Draft) => newer(true, false),
            Release::Newer(Newer::Pulled) => newer(false, true),
            _ => "[]".to_owned(),
        };
        fs::write(
            self.dir.join("releases.json"),
            format!(
                "[{{\"tag_name\": \"v0.0.0\", \"draft\": false, \"prerelease\": false}}, \
                 {{\"tag_name\": \"nightly\", \"draft\": false, \"prerelease\": false}}]\n{page}\n"
            ),
        )
        .unwrap();
        let issues = if release == Release::FuzzOpen {
            r#"[{"number": 12}, {"number": 15}]"#
        } else {
            "[]"
        };
        fs::write(self.dir.join("issues.json"), issues).unwrap();
        fs::write(
            self.dir.join("label.json"),
            r#"{"name": "fuzz", "color": "B60205"}"#,
        )
        .unwrap();
        if let Release::GitHub(call, answer) = release {
            let error = r#"{"message": "Not Found", "status": "404"}"#;
            let text = match answer {
                Answer::Fails | Answer::Object => error,
                Answer::Empty => "",
                Answer::Null => "null",
                Answer::Text => "<!DOCTYPE html>",
            };
            fs::write(self.dir.join(format!("{}.json", call.name())), text).unwrap();
            if answer == Answer::Fails {
                fs::write(self.dir.join(format!("{}.fails", call.name())), "").unwrap();
            }
        }
    }

    /// Builds `release` and runs release.yml's verify-tag script on it;
    /// returns what the script did and what it wrote to `$GITHUB_OUTPUT`.
    fn verify(release: Release) -> (Output, String) {
        let sb = Sandbox::new();
        let (key_a, public_a) = sb.key("release-a");
        let (key_b, public_b) = sb.key("release-b");
        let signers =
            |public: &str| format!("# Release keys.\nrelease namespaces=\"git\" {public}\n");
        let (origin, work, ci) = (
            sb.path("origin.git"),
            sb.dir.join("work"),
            sb.dir.join("ci"),
        );
        sb.answer_for(release);
        sb.git(&sb.dir, &["init", "-q", "--bare", &origin]);
        sb.git(&sb.dir, &["init", "-q", work.to_str().unwrap()]);
        sb.git(&work, &["remote", "add", "origin", &origin]);
        sb.commit_workspace(&work, release, &signers(&public_a));

        let tag = release.tag();
        let side = match release {
            Release::OffMain => Some("side"),
            _ => release.branch(),
        };
        if let Release::Later(subject) = release {
            sb.git(&work, &["commit", "-q", "--allow-empty", "-m", subject]);
        }
        if let Some(side) = side {
            sb.git(&work, &["switch", "-q", "-c", side]);
            let subject = format!("REL: {tag} (#1)");
            sb.git(&work, &["commit", "-q", "--allow-empty", "-m", &subject]);
        }
        let key = if release == Release::UnknownSigner {
            &key_b
        } else {
            &key_a
        };
        let signing_key = format!("user.signingKey={key}");
        match release {
            Release::Lightweight => sb.git(&work, &["tag", tag]),
            Release::Unsigned => sb.git(&work, &["tag", "-a", "-m", tag, tag]),
            _ => sb.git(
                &work,
                &[
                    "-c",
                    "gpg.format=ssh",
                    "-c",
                    &signing_key,
                    "tag",
                    "-s",
                    "-m",
                    tag,
                    tag,
                ],
            ),
        };
        let tag_ref = format!("refs/tags/{tag}");
        let mut push = vec!["push", "-q", "origin", "main", tag_ref.as_str()];
        if side.is_some() {
            sb.git(&work, &["switch", "-q", "main"]);
        }
        if let Some(branch) = release.branch() {
            // main moves on with work the patch must not carry.
            sb.git(&work, &["commit", "-q", "--allow-empty", "-m", "Next"]);
            push.push(branch);
        }
        if matches!(release, Release::Superseded | Release::Newer(_)) {
            // A newer minor, tagged on main.
            sb.git(&work, &["tag", "-a", "-m", "v0.1.0", "v0.1.0"]);
            push.push("refs/tags/v0.1.0");
        }
        if release == Release::Revoked {
            Sandbox::write(&work.join(".github/allowed_signers"), &signers(&public_b));
            sb.git(&work, &["commit", "-q", "-am", "Rotate the release key"]);
        }
        sb.git(&work, &push);

        // The runner's checkout: a clone at the tagged commit, fetched through
        // upload-pack as actions/checkout fetches. A local clone copies
        // origin.git's object files instead, and one vanished mid-copy on CI.
        sb.git(
            &sb.dir,
            &["clone", "-q", "--no-local", &origin, ci.to_str().unwrap()],
        );
        sb.git(&ci, &["checkout", "-q", "--detach", &tag_ref]);
        let script = job(&jobs(&read(WORKFLOW)), "verify-tag").step_script("Verify the tag");
        let path = sb.dir.join("verify-tag.sh");
        fs::write(&path, script).unwrap();
        // As GitHub runs `shell: bash`.
        let out = sb
            .command("bash", &ci)
            .args(["--noprofile", "--norc", "-eo", "pipefail"])
            .arg(&path)
            .env("TAG", tag)
            .output()
            .unwrap();
        let outputs = fs::read_to_string(sb.dir.join("github-output")).unwrap_or_default();
        (out, outputs)
    }
}

/// Runs a release through verify-tag and asserts the outcome; a refusal must
/// carry `reason` in its error annotation. Returns the step's outputs, the
/// `name=value` lines it wrote to `$GITHUB_OUTPUT`.
fn check(release: Release, reason: Option<&str>) -> String {
    let (out, outputs) = Sandbox::verify(release);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let name = release.tag();
    match reason {
        None => assert!(
            out.status.success(),
            "{name}: verify-tag refused a good tag\nstdout: {stdout}\nstderr: {stderr}"
        ),
        Some(reason) => {
            assert!(
                !out.status.success(),
                "verify-tag accepted a tag it must refuse ({reason})\nstdout: {stdout}"
            );
            let error = stdout
                .lines()
                .find(|line| line.starts_with("::error"))
                .unwrap_or_else(|| {
                    panic!("{name}: no error annotation\nstdout: {stdout}\nstderr: {stderr}")
                });
            assert!(
                error.contains(reason),
                "{name}: the error does not say `{reason}`: {error}\nstderr: {stderr}"
            );
        }
    }
    outputs
}

/// The value of `latest` in verify-tag's outputs: whether the tag is the
/// newest release.
fn latest(outputs: &str) -> &str {
    outputs
        .lines()
        .find_map(|line| line.strip_prefix("latest="))
        .unwrap_or_else(|| panic!("verify-tag set no `latest` output: {outputs:?}"))
}

#[test]
fn p0_ci_02_verify_tag_accepts_a_signed_tag_on_main() {
    assert_eq!(latest(&check(Release::Good, None)), "true");
}

#[test]
fn p0_ci_02_verify_tag_accepts_a_patch_on_its_hotfix_branch() {
    let hotfix = Release::Hotfix {
        tag: "v0.0.1",
        branch: "hotfix/v0.0.1",
    };
    assert_eq!(latest(&check(hotfix, None)), "true");
}

#[test]
fn p0_ci_02_verify_tag_refuses_a_hotfix_branch_of_another_tag() {
    check(
        Release::Hotfix {
            tag: "v0.0.1",
            branch: "hotfix/v0.0.2",
        },
        Some("which is not on main or hotfix/v0.0.1 (it is on hotfix/v0.0.2)"),
    );
}

#[test]
fn p0_ci_02_verify_tag_refuses_a_minor_or_pre_release_on_a_hotfix_branch() {
    let refused = Some("but a hotfix branch releases a patch alone");
    check(
        Release::Hotfix {
            tag: "v0.1.0",
            branch: "hotfix/v0.1.0",
        },
        refused,
    );
    check(
        Release::Hotfix {
            tag: "v0.0.2-rc.1",
            branch: "hotfix/v0.0.2-rc.1",
        },
        refused,
    );
}

#[test]
fn p0_ci_02_verify_tag_says_whether_the_tag_is_the_newest_release() {
    // A patch of an older minor, after a newer minor's release, and a
    // pre-release are released but are not the newest release.
    assert_eq!(latest(&check(Release::Superseded, None)), "false");
    assert_eq!(latest(&check(Release::Prerelease, None)), "false");
}

#[test]
fn p0_ci_02_only_the_newest_release_is_latest_and_bumps_the_tap() {
    let workflow = read(WORKFLOW);
    let jobs = jobs(&workflow);
    // verify-tag's output reaches host and homebrew through plan, which
    // both need.
    let verify = job(&jobs, "verify-tag");
    assert_eq!(
        verify.block("outputs"),
        ["latest: ${{ steps.verify.outputs.latest }}"]
    );
    assert!(
        verify.lines.iter().any(|line| line.trim() == "id: verify"),
        "the step `Verify the tag` has no `id: verify`"
    );
    let plan = job(&jobs, "plan");
    assert!(
        plan.block("outputs")
            .contains(&"latest: ${{ needs.verify-tag.outputs.latest }}"),
        "plan does not pass verify-tag's `latest` on"
    );
    // GitHub makes a new release its latest unless told otherwise.
    let host = job(&jobs, "host");
    let text = host.lines.join("\n");
    assert!(
        text.contains("LATEST: ${{ needs.plan.outputs.latest }}"),
        "{text}"
    );
    let create = host.step_script("Create GitHub Release");
    assert!(
        create.contains("gh release create ") && create.contains(" --latest=\"$LATEST\" "),
        "{create}"
    );
    // The tap's formula is the newest release.
    let homebrew = job(&jobs, "homebrew");
    let condition = homebrew.key("if").unwrap();
    assert!(
        condition.contains("needs.plan.outputs.latest == 'true'"),
        "{condition}"
    );
}

#[test]
fn p0_ci_02_verify_tag_refuses_a_signer_outside_allowed_signers() {
    let refused = Some("not signed by a key in .github/allowed_signers");
    check(Release::UnknownSigner, refused);
    check(Release::Unsigned, refused);
    check(Release::Revoked, refused);
    check(Release::Lightweight, Some("lightweight tag"));
}

#[test]
fn p0_ci_02_verify_tag_refuses_a_tag_off_main_or_off_version() {
    check(
        Release::OffMain,
        Some("which is not on main or hotfix/v0.0.1"),
    );
    check(
        Release::Named("v0.0.2"),
        Some("these crates have another version: probe 0.0.1"),
    );
    check(
        Release::Named("v1"),
        Some("is not a vMAJOR.MINOR.PATCH tag"),
    );
}

#[test]
fn p0_ci_02_verify_tag_refuses_an_unassembled_changelog() {
    check(
        Release::Undated,
        Some("CHANGELOG.md has no dated section for 0.0.1"),
    );
    check(
        Release::Fragment,
        Some("changelog.d still holds fragments (changelog.d/P9-X-01.md)"),
    );
}

/// A pull request merged after the release commit without a fragment (the
/// `no-changelog` label) leaves the versions, the dated section and an empty
/// `changelog.d` behind it, and its change is in no release's notes.
#[test]
fn p5_repo_03_verify_tag_refuses_a_commit_after_the_release_commit() {
    check(
        Release::Later("P9-X-01: Later (#2)"),
        Some(
            "whose subject is 'P9-X-01: Later (#2)', not 'REL: v0.0.1' (docs/RELEASING.md, step 4)",
        ),
    );
}

/// The pull request after a hotfix brings its changelog section to main
/// (docs/RELEASING.md, From a hotfix branch), so its commit too has the
/// version's dated section, under a subject that starts as the release
/// commit's does.
#[test]
fn p5_repo_03_verify_tag_refuses_the_commit_that_brings_a_hotfix_back_to_main() {
    check(
        Release::Later("REL: v0.0.1 on main (#2)"),
        Some("whose subject is 'REL: v0.0.1 on main (#2)', not 'REL: v0.0.1' "),
    );
}

/// The release commit's subject is read whole, the tag's dots as dots: with
/// or without a pull request's number, and nothing else before or after.
#[test]
fn p5_repo_03_verify_tag_reads_the_release_commits_whole_subject() {
    check(Release::Later("REL: v0.0.1"), None);
    for subject in [
        "REL: v0.0.10 (#2)",
        "REL: v0x0.1 (#2)",
        "REL: v0.0.1 (#2), again",
        "P9-X-01: After REL: v0.0.1 (#2)",
    ] {
        check(
            Release::Later(subject),
            Some(&format!("whose subject is '{subject}', not 'REL: v0.0.1' ")),
        );
    }
}

/// What `scripts/changelog.py assemble` makes, verify-tag takes: a
/// pre-release, the release after two of them, and a patch with the entries
/// a patch may hold.
#[test]
fn p5_rel_01_verify_tag_takes_what_assemble_makes() {
    let candidate = Release::Assembled {
        steps: &["v0.1.0-rc.1"],
        sections: &["Added", "Fixed"],
    };
    assert_eq!(latest(&check(candidate, None)), "false");
    let release = Release::Assembled {
        steps: &["v0.1.0-rc.1", "v0.1.0-rc.2", "v0.1.0"],
        sections: &["Added", "Removed"],
    };
    assert_eq!(latest(&check(release, None)), "true");
    let patch = Release::Assembled {
        steps: &["v0.0.2"],
        sections: &["Changed", "Fixed", "Security"],
    };
    assert_eq!(latest(&check(patch, None)), "true");
}

/// A patch tag (`vX.Y.Z`, Z > 0, no pre-release) whose section holds a
/// heading outside the sections a patch may hold releases nothing; verify-tag
/// and `assemble`'s warning hold the same set.
#[test]
fn p5_rel_01_verify_tag_refuses_a_patch_with_another_section() {
    check(
        Release::Assembled {
            steps: &["v0.0.2"],
            sections: &["Added", "Fixed"],
        },
        Some("holds only Changed, Fixed, Security, not Added (docs/RELEASING.md, Patch releases)"),
    );
    check(
        Release::Assembled {
            steps: &["v0.0.2"],
            sections: &["Deprecated", "Removed", "Security"],
        },
        Some("holds only Changed, Fixed, Security, not Deprecated, Removed ("),
    );
    let script = job(&jobs(&read(WORKFLOW)), "verify-tag").step_script("Verify the tag");
    let verify_tag: BTreeSet<&str> = script
        .lines()
        .find_map(|line| line.trim().strip_prefix("patch_sections="))
        .expect("verify-tag sets patch_sections")
        .trim_matches('"')
        .split(' ')
        .collect();
    let changelog = read("scripts/changelog.py");
    let assemble: BTreeSet<&str> = changelog
        .lines()
        .find_map(|line| line.strip_prefix("PATCH_SECTIONS = ("))
        .and_then(|rest| rest.strip_suffix(')'))
        .expect("scripts/changelog.py sets PATCH_SECTIONS")
        .split(',')
        .map(|name| name.trim().trim_matches('"'))
        .filter(|name| !name.is_empty())
        .collect();
    assert_eq!(verify_tag, assemble);
    assert_eq!(verify_tag, BTreeSet::from(["Changed", "Fixed", "Security"]));
}

/// The newest release is counted among the published GitHub Releases that
/// are not pre-releases: a newer tag whose release was never made, is a
/// draft, or was pulled, leaves a patch of the minor before it the newest.
#[test]
fn p5_rel_01_latest_counts_published_releases_that_are_not_pre_releases() {
    for newer in [Newer::Unreleased, Newer::Draft, Newer::Pulled] {
        assert_eq!(latest(&check(Release::Newer(newer), None)), "true");
    }
    assert_eq!(latest(&check(Release::Superseded, None)), "false");
}

/// An open issue labelled `fuzz`, which nightly-fuzz.yml files for a target
/// that failed, holds every release back.
#[test]
fn p5_rel_01_verify_tag_refuses_a_tag_while_a_fuzz_issue_is_open() {
    check(
        Release::FuzzOpen,
        Some("an open issue labelled fuzz holds every release back, until it is closed: #12 #15"),
    );
    let workflow = read(WORKFLOW);
    let jobs = jobs(&workflow);
    let verify = job(&jobs, "verify-tag");
    assert_eq!(
        verify.block("permissions"),
        ["contents: read", "issues: read"],
        "verify-tag reads the issues, and nothing more"
    );
    assert!(
        verify
            .lines
            .iter()
            .any(|line| line.trim() == "GH_TOKEN: ${{ github.token }}"),
        "verify-tag's gh has no token"
    );
    // The label verify-tag asks for is the one the nightly files under.
    let label = nightly_label();
    let script = verify.step_script("Verify the tag");
    assert!(
        script.contains(&format!("--state open --label {label} ")),
        "verify-tag does not ask for the open issues labelled {label}"
    );
}

/// The label nightly-fuzz.yml files its issues under.
fn nightly_label() -> String {
    read(".github/workflows/nightly-fuzz.yml")
        .split("gh issue create ")
        .nth(1)
        .and_then(|rest| rest.split("--label ").nth(1))
        .and_then(|rest| rest.split_whitespace().next())
        .expect("nightly-fuzz.yml files its issues with a label")
        .to_owned()
}

/// A renamed or deleted label `fuzz` would hide the issues it held from the
/// query by label, so verify-tag refuses every tag while the label is
/// missing: GitHub answers 404, and `gh` exits 1.
#[test]
fn p5_rel_01_verify_tag_refuses_a_tag_while_the_fuzz_label_is_missing() {
    check(
        Release::GitHub(Call::Label, Answer::Fails),
        Some("the label fuzz is missing, or GitHub did not answer"),
    );
    let label = nightly_label();
    let script = job(&jobs(&read(WORKFLOW)), "verify-tag").step_script("Verify the tag");
    assert!(
        script.contains(&format!(
            "gh api \"repos/$GITHUB_REPOSITORY/labels/{label}\")"
        )) && script.contains(&format!(".name == \"{label}\"")),
        "verify-tag does not ask for the label {label}"
    );
}

/// verify-tag takes each of GitHub's answers on its own, never through a
/// pipe whose status is jq's, and refuses the tag on anything but the
/// answer it expects: `gh` failing, or nothing, `null`, an object or text
/// with exit 0, for each of its three calls.
#[test]
fn p5_rel_01_verify_tag_refuses_a_tag_when_github_does_not_answer() {
    for (call, failed, unread) in [
        (
            Call::Label,
            "the label fuzz is missing, or GitHub did not answer",
            "cannot read the label fuzz: GitHub's answer is not that label",
        ),
        (
            Call::Issues,
            "cannot list the open issues labelled fuzz: gh failed",
            "cannot read the open issues labelled fuzz: GitHub's answer is not a JSON list",
        ),
        (
            Call::Releases,
            "cannot list the GitHub Releases: gh failed",
            "cannot read the GitHub Releases: GitHub's answer is not a JSON list",
        ),
    ] {
        eprintln!("{call:?}, {:?}", Answer::Fails);
        check(Release::GitHub(call, Answer::Fails), Some(failed));
        for answer in [Answer::Empty, Answer::Null, Answer::Object, Answer::Text] {
            eprintln!("{call:?}, {answer:?}");
            check(Release::GitHub(call, answer), Some(unread));
        }
    }
}

#[test]
fn p1_pkg_01_the_release_waits_for_the_debs() {
    let jobs = jobs(&read(WORKFLOW));
    let host = job(&jobs, "host");
    assert!(host.needs().contains(&"deb-install"));
    // deb-install runs whenever the release publishes, so a skipped one means
    // a .deb failed: the release must not take that as fine.
    let condition = host.key("if").unwrap();
    assert!(
        condition.contains("needs.deb-install.result == 'success'"),
        "{condition}"
    );
    assert!(
        !condition.contains("needs.deb-install.result == 'skipped'"),
        "{condition}"
    );
    let deb = job(&jobs, "deb").lines.join("\n");
    assert!(deb.contains("lintian --fail-on error,warning"));
    assert!(deb.contains("just deb"));
    let install = job(&jobs, "deb-install").lines.join("\n");
    for check in [
        "duscope top /usr --json",
        "cmp - <(duscope man)",
        "<(duscope completions bash)",
    ] {
        assert!(install.contains(check), "deb-install lacks {check:?}");
    }
}

/// The `- name: <step>` step's `if:` in a job, if it has one.
fn step_condition<'a>(job: &'a Job, step: &str) -> Option<&'a str> {
    let at = job
        .lines
        .iter()
        .position(|line| line.trim() == format!("- name: {step}"))
        .unwrap_or_else(|| panic!("job `{}` has no step `{step}`", job.id));
    let indent = job.lines[at].len() - job.lines[at].trim_start().len() + 2;
    job.lines[at + 1..]
        .iter()
        .take_while(|line| line.len() - line.trim_start().len() >= indent)
        .find_map(|line| line.trim().strip_prefix("if:"))
        .map(str::trim)
}

#[test]
fn p1_pkg_01_the_debs_build_on_pull_requests() {
    let jobs = jobs(&read(WORKFLOW));
    // No .deb job waits for a tag: a pull request builds, lints and installs
    // the packages, so the release is not the first run of the pipeline.
    for id in ["deb-assets", "deb", "deb-install"] {
        if let Some(condition) = job(&jobs, id).key("if") {
            assert!(
                !condition.contains("publishing == 'true'"),
                "job `{id}` runs only when publishing: {condition}"
            );
        }
    }
    // deb packages a build of its own only where there is no release archive
    // to take the binary from, which on a tag is never.
    let deb = job(&jobs, "deb");
    let condition = deb.key("if").unwrap();
    assert!(
        condition.contains(
            "needs.build-local-artifacts.result == 'success' || (needs.plan.outputs.publishing != 'true' && needs.build-local-artifacts.result == 'skipped')"
        ),
        "{condition}"
    );
    // A pull request's packages are not attested: deb, which runs on pull
    // requests, has no Attest step and its token writes nothing (P5-REL-02:
    // build-global-artifacts, for a tag alone, attests the packages).
    assert!(
        !deb.lines.iter().any(|line| line.trim() == "- name: Attest"),
        "deb attests"
    );
    assert!(
        !deb.lines
            .iter()
            .any(|line| line.trim().ends_with(": write")),
        "deb's token writes"
    );
    let install = job(&jobs, "deb-install").key("if").unwrap();
    assert!(
        install.contains("needs.deb.result == 'success'"),
        "{install}"
    );
}

#[test]
fn p1_pkg_01_the_deb_packages_the_release_archives_binary() {
    let workflow = read(WORKFLOW);
    let jobs = jobs(&workflow);
    let deb = job(&jobs, "deb");
    assert!(deb.needs().contains(&"build-local-artifacts"));
    let text = deb.lines.join("\n");
    assert!(
        text.contains("pattern: artifacts-build-local-*${{ matrix.target }}*"),
        "deb does not fetch its target's release archive"
    );
    for step in ["Fetch the release archive", "Unpack the release binary"] {
        assert_eq!(
            step_condition(deb, step),
            Some("${{ needs.build-local-artifacts.result == 'success' }}"),
            "step `{step}`"
        );
    }
    assert!(text.contains("BINARY: ${{ steps.binary.outputs.path }}"));
    assert!(text.contains("just deb \"$TARGET\" \"$BINARY\" reuse"));
    // Without a binary, `just deb` builds one as dist does, with
    // cargo-auditable, and writes the man page and completions afresh unless
    // told to reuse them.
    let justfile = read("justfile");
    let recipe: Vec<&str> = justfile
        .lines()
        .skip_while(|line| !line.starts_with("deb "))
        .take_while(|line| !line.is_empty())
        .collect();
    assert!(
        recipe[0].starts_with("deb target=\"\" binary=\"\" assets=\"write\":"),
        "{}",
        recipe[0]
    );
    assert!(
        recipe
            .iter()
            .any(|l| l.contains("cargo auditable build --release --locked -p duscope --target")),
        "just deb builds without cargo-auditable"
    );
    assert!(
        !recipe.iter().any(|l| l.contains("[[ ! -s $assets")),
        "just deb reuses assets it was not told to"
    );
    // release.yml installs the cargo-deb and cargo-auditable the justfile pins.
    let pin = |name: &str| {
        justfile
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name} := ")))
            .map(|value| value.trim_matches('"').to_owned())
    };
    assert_eq!(
        workflow_env(&workflow, "CARGO_DEB_VERSION"),
        pin("cargo_deb_version")
    );
    assert_eq!(
        workflow_env(&workflow, "CARGO_AUDITABLE_VERSION"),
        pin("cargo_auditable_version")
    );
}

/// The `key: value` pairs of each `- ` entry of a job's matrix `include:`.
fn matrix_include(job: &Job) -> Vec<BTreeMap<String, String>> {
    let mut entries: Vec<BTreeMap<String, String>> = Vec::new();
    let mut lines = job
        .lines
        .iter()
        .skip_while(|line| line.trim() != "include:")
        .skip(1)
        .peekable();
    // The entries are the lines indented at least as deep as the first dash.
    let Some(first) = lines.peek() else {
        return entries;
    };
    let indent = first.len() - first.trim_start().len();
    for line in lines.take_while(|line| line.len() - line.trim_start().len() >= indent) {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.trim_start_matches("- ").split_once(": ") else {
            continue;
        };
        if trimmed.starts_with("- ") {
            entries.push(BTreeMap::new());
        }
        if let Some(entry) = entries.last_mut() {
            entry.insert(key.to_owned(), value.trim_matches('"').to_owned());
        }
    }
    entries
}

#[test]
fn p1_pkg_01_the_deb_runners_are_dist_workspaces() {
    let config = read(DIST_CONFIG);
    let jobs = jobs(&read(WORKFLOW));
    let deb = matrix_include(job(&jobs, "deb"));
    let install = matrix_include(job(&jobs, "deb-install"));
    let musl: Vec<&&str> = TARGETS
        .iter()
        .filter(|t| t.ends_with("-linux-musl"))
        .collect();
    assert_eq!(deb.len(), musl.len(), "deb builds {deb:?}");
    for target in musl {
        // The runner dist-workspace.toml builds the target's archive on.
        let runner = dist_value(&config, target).unwrap();
        let runner = quoted(&runner)[0];
        let arch = match target.split('-').next() {
            Some("x86_64") => "amd64",
            Some("aarch64") => "arm64",
            other => panic!("no Debian architecture for {other:?}"),
        };
        let entry = deb
            .iter()
            .find(|e| e.get("target").map(String::as_str) == Some(target))
            .unwrap_or_else(|| panic!("deb does not build {target}"));
        assert_eq!(entry["runner"], runner, "deb builds {target} elsewhere");
        assert_eq!(entry["arch"], arch, "deb names {target}'s architecture");
        let installs = install
            .iter()
            .find(|e| e.get("arch").map(String::as_str) == Some(arch))
            .unwrap_or_else(|| panic!("deb-install does not install {arch}"));
        assert_eq!(
            installs["runner"], runner,
            "deb-install runs {arch} elsewhere"
        );
    }
}

#[test]
fn p1_pkg_02_the_tap_bump_follows_the_release_without_a_fork() {
    let jobs = jobs(&read(WORKFLOW));
    let homebrew = job(&jobs, "homebrew");
    assert!(homebrew.needs().contains(&"host"));
    let condition = homebrew.key("if").unwrap();
    assert!(
        condition.contains("announcement_is_prerelease"),
        "{condition}"
    );
    let script = homebrew.step_script("Open the version-bump pull request in the tap");
    assert!(script.contains("brew bump-formula-pr"));
    assert!(
        script.contains("--no-fork"),
        "a fine-grained tap token cannot fork"
    );
}

#[test]
fn p1_pkg_02_a_rerun_opens_no_second_bump() {
    let jobs = jobs(&read(WORKFLOW));
    let homebrew = job(&jobs, "homebrew");
    let script = homebrew.step_script("Open the version-bump pull request in the tap");
    let at = |needle: &str| {
        script
            .find(needle)
            .unwrap_or_else(|| panic!("the homebrew step has no `{needle}`:\n{script}"))
    };
    // Before opening anything: the formula already at the tag, or the pull
    // request (on the branch bump-formula-pr pushes, which the first
    // release's takes too) already open, ends the step with success.
    let bump = at("brew bump-formula-pr");
    let first = at("gh pr create");
    let at_tag = at("grep -qF \"\\\"$url\\\"\" \"$formula\"");
    let open = at(
        "gh pr list --repo kawadeomkar/homebrew-tap --state open --head \"bump-duscope-$version\"",
    );
    assert!(at_tag < open && open < first && first < bump, "{script}");
    assert_eq!(script.matches("exit 0").count(), 3, "{script}");
}

#[test]
fn p1_pkg_02_the_tap_is_trusted_before_the_bump_loads_its_formula() {
    let jobs = jobs(&read(WORKFLOW));
    let homebrew = job(&jobs, "homebrew");
    let script = homebrew.step_script("Open the version-bump pull request in the tap");
    let at = |needle: &str| {
        script
            .find(needle)
            .unwrap_or_else(|| panic!("the homebrew step has no `{needle}`:\n{script}"))
    };
    // Homebrew refuses a formula from a tap that is not trusted, as
    // bump-formula-pr did at v0.2.0.
    let tap = at("brew tap kawadeomkar/tap");
    let trust = at("brew trust kawadeomkar/tap");
    assert!(
        tap < trust && trust < at("brew bump-formula-pr"),
        "{script}"
    );
}

#[test]
fn p1_pkg_02_the_homebrew_job_leaves_homebrew_core_untapped() {
    let jobs = jobs(&read(WORKFLOW));
    let homebrew = job(&jobs, "homebrew");
    // bump-formula-pr reads the formula from the tap's clone. With the API
    // turned off, Homebrew first clones all of homebrew/core (1.5 GB).
    assert!(
        !homebrew
            .lines
            .iter()
            .any(|line| line.contains("HOMEBREW_NO_INSTALL_FROM_API")),
        "the homebrew job turns Homebrew's API off"
    );
}

#[test]
fn p1_pkg_02_the_first_release_opens_the_formula_as_a_pull_request() {
    let jobs = jobs(&read(WORKFLOW));
    let homebrew = job(&jobs, "homebrew");
    // The template is read from the tag's checkout.
    assert!(
        homebrew
            .lines
            .iter()
            .any(|line| line.trim().starts_with("- uses: actions/checkout@")),
        "the homebrew job checks out the repository"
    );
    let script = homebrew.step_script("Open the version-bump pull request in the tap");
    let at = |needle: &str| {
        script
            .find(needle)
            .unwrap_or_else(|| panic!("the homebrew step has no `{needle}`:\n{script}"))
    };
    // A tap without the formula gets this repository's, filled in, on the
    // branch a rerun looks for, as a pull request the tap's tests.yml
    // bottles; the bump is for a tap that has one.
    let missing = at("if [[ ! -f $formula ]]; then");
    assert!(missing < at("brew bump-formula-pr"));
    for needle in [
        "curl -fsSL \"$url\" | shasum -a 256",
        "git -C \"$tap\" switch -c \"bump-duscope-$version\"",
        "sed -e \"s|@URL@|$url|\" -e \"s|@SHA256@|$sha256|\" packaging/homebrew/duscope.rb > \"$formula\"",
        "git -C \"$tap\" push origin \"bump-duscope-$version\"",
        "gh pr create --repo kawadeomkar/homebrew-tap --base main --head \"bump-duscope-$version\"",
    ] {
        assert!(
            at(needle) > missing,
            "`{needle}` comes after the missing-formula check"
        );
    }
    assert!(
        !script.contains("::error::"),
        "a tap without the formula is not an error:\n{script}"
    );
}

#[test]
fn p1_pkg_02_the_formula_template_builds_the_binary_and_tests_paths() {
    let formula = read("packaging/homebrew/duscope.rb");
    // The two placeholders the release fills, once each.
    assert_eq!(formula.matches("url \"@URL@\"").count(), 1, "{formula}");
    assert_eq!(
        formula.matches("sha256 \"@SHA256@\"").count(),
        1,
        "{formula}"
    );
    assert_eq!(formula.matches('@').count(), 4, "no other placeholder");
    // The proposal's formula, with livecheck and a fetch that leaves the
    // build offline; the root Cargo.toml is a workspace, so the install
    // names the binary's package.
    for needle in [
        "class Duscope < Formula",
        "license any_of: [\"Apache-2.0\", \"MIT\"]",
        "livecheck do",
        "strategy :github_latest",
        "depends_on \"rust\" => :build",
        "deny_network_access!",
        "system \"cargo\", \"fetch\", *std_cargo_fetch_args",
        "system \"cargo\", \"install\", *std_cargo_args(path: \"duscope\")",
        "generate_completions_from_executable(bin/\"duscope\", \"completions\")",
        "Utils.safe_popen_read(bin/\"duscope\", \"man\")",
    ] {
        assert!(formula.contains(needle), "the formula has no `{needle}`");
    }
    assert!(
        read("duscope/Cargo.toml").contains("name = \"duscope\""),
        "the binary's package lives in duscope/"
    );
    // The test asserts on paths, never byte counts, and lists files, which
    // `top` leaves out by default.
    let test = &formula[formula.find("test do").expect("a test block")..];
    let asserts: Vec<&str> = test
        .lines()
        .filter(|line| line.trim_start().starts_with("assert"))
        .collect();
    assert!(
        asserts.iter().any(|line| line.contains("/a/big.bin")),
        "{asserts:?}"
    );
    assert!(
        asserts
            .iter()
            .all(|line| !line.chars().any(|c| c.is_ascii_digit())),
        "no byte counts: {asserts:?}"
    );
    assert!(test.contains("duscope top --files "), "{test}");
    // Ruby reads it, where Ruby is installed (every CI runner has it).
    match Command::new("ruby")
        .arg("-c")
        .arg(root().join("packaging/homebrew/duscope.rb"))
        .output()
    {
        Ok(out) => assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(_) => duscope_testkit::skip("ruby is not installed"),
    }
}

/// The conditions an `if:` joins with `&&` outside parentheses, `${{ }}` taken
/// off.
fn conjuncts(condition: &str) -> Vec<String> {
    let inner = condition
        .trim()
        .strip_prefix("${{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .unwrap_or(condition)
        .trim();
    let (mut parts, mut part, mut depth) = (Vec::new(), String::new(), 0_i32);
    let mut rest = inner;
    while let Some(c) = rest.chars().next() {
        if depth == 0 && rest.starts_with(" && ") {
            parts.push(part.trim().to_owned());
            part.clear();
            rest = &rest[4..];
            continue;
        }
        depth += match c {
            '(' => 1,
            ')' => -1,
            _ => 0,
        };
        part.push(c);
        rest = &rest[c.len_utf8()..];
    }
    parts.push(part.trim().to_owned());
    parts
}

/// The jobs of release.yml that run for a tag alone: those whose `if:`
/// requires plan's `publishing`; build-local-artifacts, whose other way in is
/// dist's `pr-run-mode` `upload`, which dist-workspace.toml does not set; and,
/// since a job without `always()` is skipped when a job it needs is, every job
/// that needs one of those without `always()`.
fn tag_only_jobs(jobs: &[Job]) -> BTreeSet<String> {
    let pr_run_mode = dist_value(&read(DIST_CONFIG), "pr-run-mode").unwrap();
    let mut tag_only = BTreeSet::new();
    loop {
        let before = tag_only.len();
        for job in jobs {
            let condition = job.key("if").unwrap_or_default();
            let parts = conjuncts(condition);
            let publishing = parts
                .iter()
                .any(|part| part == "needs.plan.outputs.publishing == 'true'");
            let dist_upload = parts.iter().any(|part| {
                part == "(needs.plan.outputs.publishing == 'true' || fromJson(needs.plan.outputs.val).ci.github.pr_run_mode == 'upload')"
            }) && pr_run_mode != "\"upload\"";
            let after_tag_only = !condition.contains("always()")
                && job.needs().iter().any(|need| tag_only.contains(*need));
            if publishing || dist_upload || after_tag_only {
                tag_only.insert(job.id.clone());
            }
        }
        if tag_only.len() == before {
            return tag_only;
        }
    }
}

/// A YAML scalar without one pair of enclosing quotes, `"` or `'`.
fn unquote(scalar: &str) -> &str {
    let scalar = scalar.trim();
    ['"', '\'']
        .into_iter()
        .find_map(|q| scalar.strip_prefix(q).and_then(|rest| rest.strip_suffix(q)))
        .unwrap_or(scalar)
}

/// A YAML mapping entry's key, unquoted, and its value, unquoted, with any
/// trailing comment dropped: `"id-token": 'write' # x` is (`id-token`, `write`).
fn key_value(entry: &str) -> Option<(&str, &str)> {
    let entry = entry.trim();
    let (key, value) = match entry.chars().next() {
        Some(q @ ('"' | '\'')) => {
            let end = entry[1..].find(q)? + 1;
            (
                &entry[1..end],
                entry[end + 1..].trim_start().strip_prefix(':')?,
            )
        }
        _ => entry.split_once(':')?,
    };
    let value = value.split(" #").next().unwrap_or_default();
    Some((key.trim(), unquote(value)))
}

/// The scopes a `permissions:` value grants write to, from its lines (the key's
/// own line first, then the deeper lines of a block): `write-all` grants every
/// scope (`*`), `read-all` and `{}` none; a flow map or a block lists them.
/// Keys and levels are read without their quotes. A value of any other form is
/// not read, and fails.
fn write_grants(lines: &[&str]) -> BTreeSet<String> {
    let (key, value) = key_value(lines[0]).unwrap_or_else(|| panic!("not a key: {}", lines[0]));
    assert_eq!(key, "permissions", "not a permissions key: {}", lines[0]);
    let entries: Vec<&str> = match value {
        "write-all" => return BTreeSet::from(["*".to_owned()]),
        "read-all" | "{}" => Vec::new(),
        "" => {
            let indent = lines[0].len() - lines[0].trim_start().len();
            lines[1..]
                .iter()
                .take_while(|line| {
                    line.trim().is_empty() || line.len() - line.trim_start().len() > indent
                })
                .map(|line| line.trim())
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .collect()
        }
        flow => flow
            .strip_prefix('{')
            .and_then(|rest| rest.strip_suffix('}'))
            .unwrap_or_else(|| panic!("a permissions value this test cannot read: {flow}"))
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .collect(),
    };
    entries
        .iter()
        .filter_map(|entry| {
            let (scope, level) = key_value(entry)
                .unwrap_or_else(|| panic!("a permission this test cannot read: {entry}"));
            (level == "write").then(|| scope.to_owned())
        })
        .collect()
}

/// Whether a line is the key `permissions`, quoted or not, at this indent.
fn is_permissions(line: &str, indent: usize) -> bool {
    line.len() - line.trim_start().len() == indent
        && key_value(line).is_some_and(|(key, _)| key == "permissions")
}

/// What of `id-token` and `attestations` write a workflow grants: through its
/// own permissions, which a job without its own inherits, and each job's that
/// widens either, in order.
fn widened(workflow: &str) -> (Vec<String>, Vec<(String, Vec<String>)>) {
    let widens = |grants: &BTreeSet<String>| -> Vec<String> {
        ["id-token", "attestations"]
            .into_iter()
            .filter(|scope| grants.contains(*scope) || grants.contains("*"))
            .map(str::to_owned)
            .collect()
    };
    let top: Vec<&str> = workflow
        .lines()
        .skip_while(|line| !is_permissions(line, 0))
        .enumerate()
        .take_while(|(n, line)| *n == 0 || line.starts_with(' ') || line.is_empty())
        .map(|(_, line)| line)
        .collect();
    assert!(
        !top.is_empty(),
        "the workflow sets no permissions of its own"
    );
    let inherited = widens(&write_grants(&top));
    let mut by_job = Vec::new();
    for job in jobs(workflow) {
        let Some(at) = job.lines.iter().position(|line| is_permissions(line, 4)) else {
            continue;
        };
        let own: Vec<&str> = job.lines[at..].iter().map(String::as_str).collect();
        let scopes = widens(&write_grants(&own));
        if !scopes.is_empty() {
            by_job.push((job.id.clone(), scopes));
        }
    }
    (inherited, by_job)
}

/// P5-REL-02: a pull request runs this file, its own copy of it, so no job that
/// runs on one holds the token's `id-token` or `attestations` write, however
/// the permissions are spelled (`write-all`, a flow map or a block, keys and
/// levels quoted or not, the job's own or the workflow's): an attestation the
/// documented check accepts is made for a tag alone. The pull request's own
/// jobs, the .debs' among them, hold neither.
#[test]
fn p5_rel_02_no_job_that_runs_on_a_pull_request_holds_id_token_or_attestations_write() {
    let workflow = read(WORKFLOW);
    let jobs = jobs(&workflow);
    let tag_only = tag_only_jobs(&jobs);
    for id in ["verify-tag", "plan", "deb-assets", "deb", "deb-install"] {
        assert!(
            !tag_only.contains(id),
            "job `{id}` runs on pull requests, but reads as tag-only"
        );
    }
    let (inherited, by_job) = widened(&workflow);
    assert!(inherited.is_empty(), "every job inherits {inherited:?}");
    let mut attesting = Vec::new();
    for (id, scopes) in &by_job {
        let job = jobs.iter().find(|job| job.id == *id).unwrap();
        assert!(
            tag_only.contains(id),
            "job `{id}` holds {scopes:?} write and runs on pull requests: {:?}",
            job.key("if")
        );
        if scopes.iter().any(|scope| scope == "attestations") {
            attesting.push(id.as_str());
        }
    }
    assert_eq!(
        attesting,
        ["build-local-artifacts", "build-global-artifacts"],
        "the jobs that attest"
    );
}

/// P5-REL-02: the reader of the test above takes YAML's quotes off keys and
/// levels, as GitHub does: `deb`, which runs on pull requests, given
/// `id-token` or `attestations` write in each quoted spelling, or the
/// workflow given it, reads as holding it.
#[test]
fn p5_rel_02_quoted_permission_keys_and_levels_are_read() {
    let workflow = read(WORKFLOW);
    let (inherited, by_job) = widened(&workflow);
    assert!(inherited.is_empty() && by_job.iter().all(|(id, _)| id != "deb"));
    for (permissions, want) in [
        (
            r#"    permissions: { contents: read, "id-token": write }"#,
            "id-token",
        ),
        (
            "    permissions: { contents: read, 'id-token': 'write' }",
            "id-token",
        ),
        ("    permissions:\n      id-token: \"write\"", "id-token"),
        (
            "    permissions:\n      'attestations': 'write' # quoted",
            "attestations",
        ),
        (
            "    \"permissions\":\n      \"id-token\": write",
            "id-token",
        ),
        ("    'permissions': \"write-all\"", "attestations"),
    ] {
        let given = workflow.replacen("\n  deb:\n", &format!("\n  deb:\n{permissions}\n"), 1);
        let (_, by_job) = widened(&given);
        let deb = by_job.iter().find(|(id, _)| id == "deb");
        assert!(
            deb.is_some_and(|(_, scopes)| scopes.iter().any(|scope| scope == want)),
            "`deb` given\n{permissions}\nreads as {deb:?}"
        );
    }
    for permissions in [
        "permissions: { contents: read, 'id-token': \"write\" }",
        "\"permissions\":\n  \"attestations\": write",
    ] {
        let given = workflow.replacen(
            "\npermissions:\n  contents: read\n",
            &format!("\n{permissions}\n"),
            1,
        );
        assert_ne!(given, workflow);
        let (inherited, _) = widened(&given);
        assert!(
            !inherited.is_empty(),
            "the workflow given\n{permissions}\nreads as granting nothing"
        );
    }
}

/// P5-REL-02: build-global-artifacts, for a tag alone, adds the two .debs to
/// dist's `sha256.sum` and attests the shell installer, `sha256.sum` and the
/// .debs; the release waits for it, and the .debs' install tests, whose
/// containers come from Docker Hub, start only after it.
#[test]
fn p5_rel_02_the_installer_sha256_sum_and_the_debs_are_attested() {
    let jobs = jobs(&read(WORKFLOW));
    let global = job(&jobs, "build-global-artifacts");
    assert!(tag_only_jobs(&jobs).contains("build-global-artifacts"));
    assert!(global.needs().contains(&"deb"), "{:?}", global.needs());
    let steps: Vec<&str> = global
        .lines
        .iter()
        .filter_map(|line| line.trim().strip_prefix("- name: "))
        .collect();
    let at = |name: &str| {
        steps
            .iter()
            .position(|step| *step == name)
            .unwrap_or_else(|| panic!("build-global-artifacts has no step `{name}`: {steps:?}"))
    };
    assert!(
        at("Fetch local artifacts") < at("Add the .debs to sha256.sum")
            && at("Add the .debs to sha256.sum") < at("Attest")
            && at("Attest") < at("\"Upload artifacts\""),
        "{steps:?}"
    );
    let text = global.lines.join("\n");
    let attest = &text[text.find("- name: Attest").unwrap()..];
    let subjects: Vec<&str> = attest
        .lines()
        .skip_while(|line| line.trim() != "subject-path: |")
        .skip(1)
        .take_while(|line| line.starts_with("            "))
        .map(str::trim)
        .collect();
    assert_eq!(
        subjects,
        [
            "target/distrib/duscope-installer.sh",
            "target/distrib/sha256.sum",
            "target/distrib/duscope_*.deb"
        ]
    );
    assert!(
        attest.contains("uses: actions/attest@"),
        "the step attests: {attest}"
    );
    let install = job(&jobs, "deb-install");
    assert!(install.needs().contains(&"build-global-artifacts"));
    let host = job(&jobs, "host").key("if").unwrap();
    assert!(
        host.contains("needs.build-global-artifacts.result == 'success'")
            && !host.contains("needs.build-global-artifacts.result == 'skipped'"),
        "a release without its attested installer is not published: {host}"
    );
}

/// P5-REL-02: build-global-artifacts' step that adds the .debs to
/// `sha256.sum`, run on files laid out as the job has them: dist's sum
/// (`<sha256> *<name>`, then an empty line, as dist 0.33.1 writes it) gains
/// the two .debs' lines, in the same form, and checks; with one .deb it fails.
#[test]
fn p5_rel_02_the_sums_step_adds_the_debs_to_dists_sum() {
    let jobs = jobs(&read(WORKFLOW));
    let global = job(&jobs, "build-global-artifacts");
    if Command::new("sha256sum").arg("--version").output().is_err() {
        duscope_testkit::skip("sha256sum is not installed");
        return;
    }
    let script = global.step_script("Add the .debs to sha256.sum");
    let run = |debs: &[&str]| {
        let dir = tempfile::tempdir().unwrap();
        let distrib = dir.path().join("target/distrib");
        fs::create_dir_all(&distrib).unwrap();
        for (name, bytes) in [("source.tar.gz", "source"), ("duscope-installer.sh", "sh")]
            .into_iter()
            .chain(debs.iter().map(|deb| (*deb, *deb)))
        {
            fs::write(distrib.join(name), bytes).unwrap();
        }
        let sum = Command::new("sha256sum")
            .args(["--binary", "source.tar.gz"])
            .current_dir(&distrib)
            .output()
            .unwrap();
        let mut dist = String::from_utf8(sum.stdout).unwrap();
        dist.push('\n');
        fs::write(distrib.join("sha256.sum"), dist).unwrap();
        let out = Command::new("bash")
            .args(["-e", "-c", &script])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let sum = fs::read_to_string(distrib.join("sha256.sum")).unwrap();
        (out, sum)
    };
    let (out, sum) = run(&["duscope_1.2.3_amd64.deb", "duscope_1.2.3_arm64.deb"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names: Vec<&str> = sum
        .lines()
        .map(|line| {
            let (hash, name) = line.split_once(" *").unwrap_or_else(|| panic!("{line:?}"));
            assert!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
            name
        })
        .collect();
    assert_eq!(
        names,
        [
            "source.tar.gz",
            "duscope_1.2.3_amd64.deb",
            "duscope_1.2.3_arm64.deb"
        ],
        "{sum}"
    );
    let (out, _) = run(&["duscope_1.2.3_amd64.deb"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("expected the two .debs"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// P5-REL-02: dist writes a release's notes with `gh attestation verify
/// <file> --repo kawadeomkar/duscope`, which an attestation made by any run of
/// any workflow of the repository passes. host's step publishes them naming
/// this file and the tag, as README.md's command does, and refuses notes with
/// a check that names neither.
#[test]
fn p5_rel_02_the_release_notes_check_attestations_by_the_release_workflow_at_the_tag() {
    let jobs = jobs(&read(WORKFLOW));
    let host = job(&jobs, "host");
    let script = host.step_script("Create GitHub Release");
    assert!(
        !script.contains("${{"),
        "the step's script reads its values from env"
    );
    let dist = "## Verifying GitHub Artifact Attestations\n\n\
        ```sh\ngh attestation verify <file-path of downloaded artifact> --repo kawadeomkar/duscope\n```\n\n\
        ```sh\ngh attestation verify <file-path of downloaded artifact> --bundle <file-path of downloaded attestation> --repo kawadeomkar/duscope\n```\n";
    let run = |body: &str| {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let gh = bin.join("gh");
        fs::write(
            &gh,
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  case $1 in --notes-file) cp \"$2\" \"$NOTES\" ;; esac\n  shift\ndone\necho \"$*\" > /dev/null\n",
        )
        .unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        let notes = dir.path().join("notes.md");
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let out = Command::new("bash")
            .args(["-e", "-c", &script])
            .current_dir(dir.path())
            .env("PATH", path)
            .env("RUNNER_TEMP", dir.path())
            .env("NOTES", &notes)
            .env("ANNOUNCEMENT_BODY", body)
            .env("ANNOUNCEMENT_TITLE", "v1.2.3")
            .env("PRERELEASE_FLAG", "")
            .env("RELEASE_COMMIT", "0123456789abcdef0123456789abcdef01234567")
            .env("LATEST", "true")
            .env("TAG", "v1.2.3")
            .output()
            .unwrap();
        (out, fs::read_to_string(&notes).unwrap_or_default())
    };
    let (out, notes) = run(&format!("## Release Notes\n\n- a change\n\n{dist}"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let checks: Vec<&str> = notes
        .lines()
        .filter(|line| line.contains("gh attestation verify"))
        .collect();
    assert_eq!(checks.len(), 2, "{notes}");
    for check in checks {
        assert!(
            check.ends_with(
                " --repo kawadeomkar/duscope --signer-workflow kawadeomkar/duscope/.github/workflows/release.yml --source-ref refs/tags/v1.2.3"
            ),
            "{check}"
        );
    }
    assert!(notes.contains("- a change"), "{notes}");
    // A check the step cannot rewrite stops the release before it is made.
    let (out, notes) = run("```sh\ngh attestation verify <file> --owner kawadeomkar\n```\n");
    assert!(!out.status.success());
    assert!(notes.is_empty(), "the release was created: {notes}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("::error::"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// A job's `environment:`, in either form.
fn environment(job: &Job) -> Option<&str> {
    match job.key("environment") {
        Some("") => job
            .block("environment")
            .into_iter()
            .find_map(|entry| entry.strip_prefix("name: ")),
        other => other,
    }
}

/// The name of the step a line of the job belongs to (its `- name:`, or its
/// first line), or None for a line above the steps.
fn step_of(job: &Job, n: usize) -> Option<String> {
    let start = job.lines[..=n].iter().rposition(|line| {
        line.starts_with("      - ") && line.len() - line.trim_start().len() == 6
    })?;
    Some(
        job.lines[start]
            .trim()
            .trim_start_matches("- ")
            .trim_start_matches("name: ")
            .to_owned(),
    )
}

/// P5-REL-02: every secret release.yml and apt.yml read (the run's own
/// `GITHUB_TOKEN` aside) lives in an environment that the job reading it
/// names, and reaches one step of one job, never a job's `env:`. Nothing reads
/// the `secrets` context but by name (`toJSON(secrets)` or `secrets[...]`
/// hands a job every repository secret), and no job passes them on
/// (`secrets: inherit`).
#[test]
fn p5_rel_02_each_secret_lives_in_an_environment_its_job_names() {
    let mut found = BTreeSet::new();
    for file in [WORKFLOW, ".github/workflows/apt.yml"] {
        let workflow = read(file);
        // Comments aside, every `secrets` is `secrets.NAME`.
        for (n, line) in workflow.lines().enumerate() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            for (at, _) in line.match_indices("secrets") {
                let before = line[..at].chars().next_back();
                if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    continue;
                }
                let after = &line[at + "secrets".len()..];
                assert!(
                    after
                        .strip_prefix('.')
                        .and_then(|rest| rest.chars().next())
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_'),
                    "{file}:{}: the secrets context read but by name: {line}",
                    n + 1
                );
            }
        }
        let before_jobs = &workflow[..workflow.find("\njobs:\n").unwrap()];
        assert!(
            !before_jobs.contains("secrets."),
            "{file}: a secret outside a job"
        );
        for job in jobs(&workflow) {
            for (n, line) in job.lines.iter().enumerate() {
                let mut rest = line.as_str();
                while let Some(at) = rest.find("secrets.") {
                    rest = &rest[at + "secrets.".len()..];
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if name == "GITHUB_TOKEN" {
                        continue;
                    }
                    let env = environment(&job).unwrap_or_else(|| {
                        panic!(
                            "{file}: job `{}` reads {name} and names no environment",
                            job.id
                        )
                    });
                    // A step's `env:` is indented by ten spaces; the job's by six.
                    let indent = line.len() - line.trim_start().len();
                    let block = job.lines[..n]
                        .iter()
                        .rev()
                        .find(|l| l.trim() == "env:")
                        .map(|l| l.len() - l.trim_start().len());
                    let step =
                        step_of(&job, n).filter(|_| indent >= 10 && block == Some(indent - 2));
                    let step = step.unwrap_or_else(|| {
                        panic!(
                            "{file}: job `{}` gives {name} to more than one step: {line}",
                            job.id
                        )
                    });
                    found.insert((name, job.id.clone(), env.to_owned(), step));
                }
            }
        }
    }
    // One entry a secret: a second step, or a second job, reading one is a
    // second entry.
    let want: BTreeSet<(String, String, String, String)> = [
        (
            "HOMEBREW_GITHUB_API_TOKEN",
            "homebrew",
            "tap",
            "Open the version-bump pull request in the tap",
        ),
        (
            "APT_SIGNING_SUBKEY",
            "build",
            "apt",
            "Import the signing subkey",
        ),
        (
            "APT_SIGNING_PASSPHRASE",
            "build",
            "apt",
            "Build, sign and verify the repository",
        ),
    ]
    .into_iter()
    .map(|(a, b, c, d)| (a.to_owned(), b.to_owned(), c.to_owned(), d.to_owned()))
    .collect();
    assert_eq!(found, want);
}

/// P5-REL-02: the jobs that name an environment, and the environments
/// docs/github-settings.md sets up for them: `tap` (homebrew's token) and
/// `release` (publish-crates, which crates.io's trusted publishers name, and
/// which waits for the author's approval), each for `v*` tags, for jobs that run for a tag
/// alone; `apt` (the signing secrets) and `github-pages` from `main`. RELEASING.md
/// says where each secret and the publishing gate are set, and the gate's
/// limit.
#[test]
fn p5_rel_02_the_environments_are_named_by_their_jobs_and_set_up() {
    let mut named = BTreeSet::new();
    for file in [WORKFLOW, ".github/workflows/apt.yml"] {
        for job in jobs(&read(file)) {
            if let Some(env) = environment(&job) {
                named.insert((job.id.clone(), env.to_owned()));
            }
        }
    }
    let want: BTreeSet<(String, String)> = [
        ("homebrew", "tap"),
        ("publish-crates", "release"),
        ("build", "apt"),
        ("publish", "github-pages"),
    ]
    .into_iter()
    .map(|(job, env)| (job.to_owned(), env.to_owned()))
    .collect();
    assert_eq!(named, want);
    let tag_only = tag_only_jobs(&jobs(&read(WORKFLOW)));
    assert!(tag_only.contains("homebrew") && tag_only.contains("publish-crates"));

    let settings = read("docs/github-settings.md");
    for (env, policy) in [
        ("tap", "-f name='v*' -f type=tag"),
        ("release", "-f name='v*' -f type=tag"),
        ("apt", "-f name=main -f type=branch"),
        ("github-pages", "-f name=main -f type=branch"),
    ] {
        let command = format!(
            "gh api -X POST repos/kawadeomkar/duscope/environments/{env}/deployment-branch-policies {policy}"
        );
        assert!(
            settings.contains(&command),
            "docs/github-settings.md lacks `{command}`"
        );
    }
    let release = settings
        .split("\n- [ ] `release`: ")
        .nth(1)
        .and_then(|rest| rest.split("\n- [").next())
        .expect("docs/github-settings.md sets up the release environment");
    let release = release.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "waits for the author's approval on the run's page",
        "tick the protection rule that requires approval before a deployment",
        "the workflow `release.yml` and the environment `release`: delete the one with no environment",
    ] {
        assert!(
            release.contains(needle),
            "the release environment's item lacks `{needle}`"
        );
    }
    let releasing = read("docs/RELEASING.md");
    for (secret, env) in [
        ("`HOMEBREW_GITHUB_API_TOKEN`", "tap"),
        ("`APT_SIGNING_SUBKEY` and `APT_SIGNING_PASSPHRASE`", "apt"),
    ] {
        let row = releasing
            .lines()
            .find(|line| line.starts_with(&format!("| {secret} |")))
            .unwrap_or_else(|| panic!("RELEASING.md's Secrets table has no row {secret}"));
        assert!(
            row.contains(&format!("| the `{env}` environment, ")),
            "RELEASING.md does not set {secret} in `{env}`: {row}"
        );
    }
    let trusted = releasing
        .lines()
        .find(|line| line.starts_with("| crates.io trusted publishing |"))
        .unwrap();
    assert!(
        trusted.contains("the `release` environment, which deploys from `v*` tags alone after the author's approval"),
        "{trusted}"
    );
    let releasing = releasing.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "each crate's one trusted publisher names `release` too",
        "The limit: the environment stops a run of another ref and a run nobody approved, not a credential that administers the repository.",
        "`publish-crates` waits for your approval in the `release` environment",
        "gh secret set HOMEBREW_GITHUB_API_TOKEN --env tap",
    ] {
        assert!(releasing.contains(needle), "RELEASING.md lacks `{needle}`");
    }
    assert!(
        read("docs/apt.md").contains("gh secret set APT_SIGNING_SUBKEY --env apt < subkey.asc")
    );
}

/// The keys of the step with this name at the step's own level (the one after
/// its dash included), comments dropped.
fn step_keys<'a>(job: &'a Job, name: &str) -> Vec<&'a str> {
    const STEP: &str = "      - ";
    let named = job
        .lines
        .iter()
        .position(|line| {
            let entry = line.trim().trim_start_matches("- ");
            entry.strip_prefix("name:").map(|n| unquote(n.trim())) == Some(name)
        })
        .unwrap_or_else(|| panic!("job `{}` has no step `{name}`", job.id));
    let start = job.lines[..=named]
        .iter()
        .rposition(|line| line.starts_with(STEP))
        .unwrap_or_else(|| panic!("job `{}`: step `{name}` has no dash", job.id));
    let end = job.lines[start + 1..]
        .iter()
        .position(|line| {
            line.starts_with(STEP) || (line.starts_with("    ") && !line.starts_with("      "))
        })
        .map_or(job.lines.len(), |n| start + 1 + n);
    job.lines[start..end]
        .iter()
        .filter_map(|line| {
            line.strip_prefix(STEP).or_else(|| {
                line.strip_prefix("        ")
                    .filter(|rest| !rest.starts_with(' '))
            })
        })
        .filter(|key| !key.starts_with('#'))
        .collect()
}

/// The `x86_64` macOS archive is cross-compiled on the Apple-silicon runner, so
/// build-local-artifacts runs its binary there under Rosetta 2, after dist
/// builds the archive and before it is attested: its version, then a saved
/// scan of the fixture tree, which must answer ok. A failure stops the job: the
/// step cannot fail softly, and the steps that attest and upload the archive
/// run only after every step before them passed.
#[test]
fn p5_repo_01a_the_x86_64_macos_archive_runs_before_it_is_attested() {
    const STEP: &str = "Run the x86_64 macOS binary";
    let runners: Vec<String> = read(DIST_CONFIG)
        .lines()
        .skip_while(|line| line.trim() != "[dist.github-custom-runners]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .map(|line| line.split_whitespace().collect::<String>())
        .collect();
    assert!(
        runners.contains(&"x86_64-apple-darwin=\"macos-26\"".to_owned()),
        "{DIST_CONFIG}: x86_64-apple-darwin no longer builds on the Apple-silicon runner: {runners:?}"
    );
    let jobs = jobs(&read(WORKFLOW));
    let build = job(&jobs, "build-local-artifacts");
    let position = |needle: &str| {
        build
            .lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("build-local-artifacts has no line with `{needle}`"))
    };
    let step = position(&format!("- name: {STEP}"));
    assert!(
        position("dist build") < step && step < position("- name: Attest"),
        "the x86_64 binary runs after dist builds the archive and before it is attested"
    );
    let condition = build.lines[step..]
        .iter()
        .take_while(|line| !line.trim().starts_with("run:"))
        .find_map(|line| line.trim().strip_prefix("if:"))
        .unwrap_or_else(|| panic!("step `{STEP}` has no `if:`"));
    assert!(
        condition.contains("contains(matrix.targets, 'x86_64-apple-darwin')"),
        "step `{STEP}` runs only where the x86_64 macOS target builds: {condition}"
    );
    let script = build.step_script(STEP);
    for needle in [
        "set -euo pipefail",
        "--install-rosetta",
        "target/distrib/duscope-x86_64-apple-darwin.tar.",
        "lipo -archs",
        "arch -x86_64 \"$binary\" --version",
        "just fixtures",
        "arch -x86_64 \"$binary\" scan ",
        "fixtures.noindex/tree --save --json",
        "grep -q '\"ok\":true'",
    ] {
        assert!(
            script.contains(needle),
            "step `{STEP}` does not run `{needle}`:\n{script}"
        );
    }
    let syntax = Command::new("bash")
        .args(["-n", "-c", &script])
        .output()
        .unwrap();
    assert!(
        syntax.status.success(),
        "step `{STEP}` is not valid bash: {}",
        String::from_utf8_lossy(&syntax.stderr)
    );

    assert_eq!(
        build.key("continue-on-error"),
        None,
        "build-local-artifacts goes on past a failed step"
    );
    let keys = step_keys(build, STEP);
    assert!(
        keys.iter().any(|key| key.starts_with("if:"))
            && !keys.iter().any(|key| key.starts_with("continue-on-error:")),
        "step `{STEP}` can fail without failing the job: {keys:?}"
    );
    for after in ["Attest", "Post-build", "Upload artifacts"] {
        let keys = step_keys(build, after);
        assert!(
            !keys.iter().any(|key| key.starts_with("if:")),
            "step `{after}` has an `if:`, so it may run after `{STEP}` failed: {keys:?}"
        );
    }
}
