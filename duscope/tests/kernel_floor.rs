//! P5-REPO-01A: `scripts/kernel-floor.sh` runs the justfile's Linux platform
//! tests on the oldest kernel duscope supports, and leaves some of them out by
//! name, each with its reason. Every name it leaves out is on the justfile's
//! `platform-tests` list, and the script stops when one is not, so a renamed
//! test meets a decision there rather than a run that cannot pass. The script
//! takes the list's Linux tests as its names without `macos`, and compares
//! what it finds with the recipe's Linux count, so the two agree here too.
//!
//! The script is read as text; it builds and runs only on Linux, with musl.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::path::{Path, PathBuf};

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
