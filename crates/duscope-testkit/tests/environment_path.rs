//! P5-REPO-02B: a test environment's path is as long whatever `TMPDIR` is,
//! so a test that reads a path off a screen, which cuts or wraps a long one,
//! answers alike on every run.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;

/// What the child prints before its environment's path.
const MADE: &str = "environment made at ";

/// An environment's path, made in a process of its own whose `TMPDIR` is
/// `tmpdir`, and all that process said on stderr.
fn made_under(env: &TestEnv, tmpdir: &Path) -> (PathBuf, String) {
    let out = env
        .command(std::env::current_exe().unwrap())
        .env("TMPDIR", tmpdir)
        .args(["--exact", "p5_repo_02b_child_makes_an_environment"])
        .args(["--ignored", "--nocapture"])
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{stdout}{stderr}");
    let made = stderr
        .lines()
        .find_map(|line| line.strip_prefix(MADE))
        .unwrap_or_else(|| panic!("the child did not run: {stdout}{stderr}"));
    (PathBuf::from(made), stderr.clone().into_owned())
}

#[test]
fn p5_repo_02b_an_environments_path_is_as_long_whatever_tmpdir_is() {
    let env = TestEnv::new();
    let short = env.tmp_dir();
    let longer = |len: usize| short.join("x".repeat(len - short.as_os_str().len() - 1));
    for tmpdir in [short.clone(), longer(124), longer(200)] {
        fs::create_dir_all(&tmpdir).unwrap();
        let (made, stderr) = made_under(&env, &tmpdir);
        assert_eq!(made.parent(), env.root().parent(), "{stderr}");
        assert_eq!(
            made.as_os_str().len(),
            env.root().as_os_str().len(),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!("not in TMPDIR ({})", tmpdir.display())),
            "{stderr}"
        );
        // It went with the process that made it.
        assert!(!made.exists(), "{}", made.display());
    }
}

#[test]
#[ignore = "run in a child process by p5_repo_02b_an_environments_path_is_as_long_whatever_tmpdir_is"]
fn p5_repo_02b_child_makes_an_environment() {
    eprintln!("{MADE}{}", TestEnv::new().root().display());
}
