//! P5-REPO-01A: `scripts/kernel-floor.sh` runs the justfile's Linux platform
//! tests on the oldest kernel duscope supports, and leaves some of them out by
//! name, each with its reason. Every name it leaves out is on the justfile's
//! `platform-tests` list, and the script stops when one is not, so a renamed
//! test meets a decision there rather than a run that cannot pass. The script
//! takes the list's Linux tests as its names without `macos`, and compares
//! what it finds with the recipe's Linux count, so the two agree here too.
//!
//! P5-REPO-02B: a test's environment is in the system's temporary directory,
//! outside the directory the script runs the tests in, so the script lists the
//! mounts in those environments before the tests and after them, and fails the
//! run for one that is new.
//!
//! The script is read as text; it builds and runs only on Linux, with musl.
//! Its functions that list and compare the mounts run here, on a table of
//! mounts written by the test.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;

const SCRIPT: &str = "scripts/kernel-floor.sh";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let path = root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The lines of the justfile's `platform-tests` recipe, as the script reads
/// them: from the recipe's line to the next unindented one.
fn recipe(justfile: &str) -> Vec<&str> {
    let mut lines = justfile
        .lines()
        .skip_while(|line| !line.starts_with("platform-tests:"));
    let head = lines
        .next()
        .expect("the justfile has no platform-tests recipe");
    std::iter::once(head)
        .chain(lines.take_while(|line| line.is_empty() || line.starts_with(char::is_whitespace)))
        .collect()
}

/// The names of the recipe's `tests=( ... )` list.
fn platform_tests(recipe: &[&str]) -> Vec<String> {
    recipe
        .iter()
        .skip_while(|line| line.trim() != "tests=(")
        .skip(1)
        .take_while(|line| line.trim() != ")")
        .flat_map(|line| line.split_whitespace())
        .map(str::to_owned)
        .collect()
}

/// The recipe's count of Linux tests, `*) expected=N ...`.
fn linux_count(recipe: &[&str]) -> usize {
    recipe
        .iter()
        .find_map(|line| line.trim().strip_prefix("*) expected="))
        .and_then(|rest| rest.split_whitespace().next())
        .expect("the recipe has no `*) expected=` count")
        .parse()
        .unwrap()
}

/// The tests the script leaves out by name: its `<what>_test=<name>` lines,
/// as (variable, name).
fn left_out(script: &str) -> Vec<(String, String)> {
    script
        .lines()
        .filter_map(|line| line.split_once("_test="))
        .filter(|(what, _)| !what.is_empty() && what.chars().all(|c| c.is_ascii_lowercase()))
        .map(|(what, name)| (format!("{what}_test"), name.trim().to_owned()))
        .collect()
}

#[test]
fn p5_repo_01a_each_test_the_kernel_floor_leaves_out_is_on_the_platform_list() {
    let script = read(SCRIPT);
    let justfile = read("justfile");
    let list = platform_tests(&recipe(&justfile));
    let left_out = left_out(&script);
    let variables: Vec<&str> = left_out.iter().map(|(v, _)| v.as_str()).collect();
    assert!(
        variables.contains(&"symbol_test") && variables.contains(&"hfsplus_test"),
        "{SCRIPT} leaves out {left_out:?}: the symbol test (a static musl build imports \
         nothing) and the HFS+ test (no mkfs.hfsplus on Debian 11) are both expected"
    );
    // The line that stops the run when the justfile no longer holds a name.
    let checked = script
        .lines()
        .find(|line| line.trim_start().starts_with("for name in \"$"))
        .unwrap_or_else(|| panic!("{SCRIPT} checks no name it leaves out against the list"));
    for (variable, name) in &left_out {
        assert!(
            list.contains(name),
            "{SCRIPT} leaves out {name}, which the justfile's platform-tests list does not hold"
        );
        assert!(
            !name.contains("macos"),
            "{SCRIPT} leaves out {name}, a macOS test it never reads"
        );
        assert!(
            checked.contains(&format!("\"${variable}\"")),
            "{SCRIPT} does not stop when the list loses ${variable}: {checked}"
        );
        // The summary names each test left out, with why.
        assert!(
            script.contains(&format!("skipped by name: ${variable}: "))
                || script.contains(&format!("HFSPLUS_TEST=${variable}")),
            "{SCRIPT}'s summary does not name ${variable}"
        );
    }
}

#[test]
fn p5_repo_01a_the_platform_lists_linux_count_is_its_names_without_macos() {
    let justfile = read("justfile");
    let recipe = recipe(&justfile);
    let list = platform_tests(&recipe);
    let linux = list.iter().filter(|name| !name.contains("macos")).count();
    assert_eq!(
        linux,
        linux_count(&recipe),
        "the platform-tests list holds {linux} names without `macos`, which {SCRIPT} runs \
         on Linux, and the recipe counts another number of Linux tests"
    );
}

/// The definition of the script's function `name`, to the line that ends it.
fn function<'a>(script: &'a str, name: &str) -> &'a str {
    let start = script
        .find(&format!("\n{name}() {{\n"))
        .unwrap_or_else(|| panic!("{SCRIPT} has no function {name}"));
    let end = script[start..].find("\n}\n").unwrap();
    &script[start..start + end + 3]
}

/// What the script names as left mounted, a mount point a line, when the
/// machine's table of mounts is `before` ahead of the tests and `after` once
/// they ended.
fn named(env: &TestEnv, before: &str, after: &str) -> String {
    let script = read(SCRIPT);
    let tables = [("before", before), ("after", after)].map(|(name, table)| {
        let file = env.tmp_dir().join(name);
        std::fs::write(&file, table).unwrap();
        file
    });
    // `on_host` as the script's own does for `--here`, on the test's table.
    let run = format!(
        "set -euo pipefail\n\
         on_host() {{ bash -c \"$1\"; }}\n\
         export table\n{}{}\
         table=$1; before=$(environment_mounts)\n\
         table=$2; after=$(environment_mounts)\n\
         new_mounts \"$before\" \"$after\"\n",
        function(&script, "environment_mounts").replace("/proc/self/mounts", "\"$table\""),
        function(&script, "new_mounts"),
    );
    let out = env
        .command("bash")
        .args(["-c", &run, "bash"])
        .args(&tables)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && err.is_empty(), "{err}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn p5_repo_02b_the_kernel_floor_names_a_mount_left_in_a_test_environment() {
    let env = TestEnv::new();
    let tmp = std::fs::canonicalize("/tmp").unwrap();
    let tmp = tmp.to_str().unwrap();
    // No mount of a test environment: a file system beside them, one whose
    // source is named as one, and one in the run's directory, which the
    // script looks for by itself.
    let machine = format!(
        "/dev/root / ext4 rw 0 0\ntmpfs {tmp}/other tmpfs rw 0 0\n\
         {tmp}/duscope-test-AAAAAA/tmp/image /mnt fuseblk rw 0 0\n\
         tmpfs /var/tmp/run/floor/tmp/duscope-test-BBBBBB/full tmpfs rw 0 0\n"
    );
    let theirs = format!("tmpfs {tmp}/duscope-test-CCCCCC/tmp/full tmpfs rw 0 0\n");
    let left = format!("/dev/loop3 {tmp}/duscope-test-DDDDDD/tmp/a\\040b ext4 rw 0 0\n");
    let point = format!("{tmp}/duscope-test-DDDDDD/tmp/a\\040b");

    assert_eq!(named(&env, &machine, &machine), "");
    assert_eq!(
        named(&env, &machine, &format!("{machine}{left}")),
        point,
        "one the run left"
    );
    let before = format!("{machine}{theirs}");
    assert_eq!(
        named(&env, &before, &before),
        "",
        "one that was there before"
    );
    assert_eq!(
        named(&env, &before, &format!("{left}{before}")),
        point,
        "one the run left, beside one that was there before"
    );
    assert_eq!(
        named(&env, &before, &machine),
        "",
        "one that was there before and has gone"
    );
}

#[test]
fn p5_repo_02b_the_kernel_floor_looks_where_the_testkit_makes_environments() {
    let script = read(SCRIPT);
    let listing = function(&script, "environment_mounts");
    assert!(
        listing.contains("$(readlink -f /tmp)/duscope-test-"),
        "{SCRIPT} looks elsewhere: {listing}"
    );
    let env = TestEnv::new();
    let name = env.root().file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("duscope-test-"), "{name}");
    // The script's machines are Linux ones.
    if cfg!(target_os = "linux") {
        assert_eq!(
            env.root().parent().unwrap(),
            std::fs::canonicalize("/tmp").unwrap()
        );
    }
    // Before the tests run and after, and a new one fails the run.
    let line = |what: &str| {
        script
            .lines()
            .position(|line| line.trim_start().starts_with(what))
            .unwrap_or_else(|| panic!("{SCRIPT} has no line {what}"))
    };
    let before = line("mounts_before=$(environment_mounts)");
    let tests = line("on_host \"FILESYSTEMS=");
    let after = line("if mounts_after=$(environment_mounts)");
    assert!(before < tests && tests < after, "{before} {tests} {after}");
}

#[test]
fn p5_repo_01a_the_readers_take_the_list_and_the_names_left_out() {
    let justfile = "\
check: fmt

platform-tests:
    #!/usr/bin/env bash
    tests=(
      p1_a_linux_test
      p1_b_macos_test
      mod::p1_c_test p1_d_test
    )
    case \"$(uname -s)\" in
      Darwin) expected=2 debug_expected=5 ;;
      *) expected=3 debug_expected=0 ;;
    esac

stress:
    tests=(
      p9_not_this_one
    )
";
    let recipe = recipe(justfile);
    assert_eq!(
        platform_tests(&recipe),
        [
            "p1_a_linux_test",
            "p1_b_macos_test",
            "mod::p1_c_test",
            "p1_d_test"
        ]
    );
    assert_eq!(linux_count(&recipe), 3);
    let script = "\
floor_version=5.10
symbol_test=p1_d_test
hfsplus_test=p1_a_linux_test
HFSPLUS_TEST=$hfsplus_test run.sh
";
    assert_eq!(
        left_out(script),
        [
            ("symbol_test".to_owned(), "p1_d_test".to_owned()),
            ("hfsplus_test".to_owned(), "p1_a_linux_test".to_owned())
        ]
    );
}
