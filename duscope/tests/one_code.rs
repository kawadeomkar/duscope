//! P5-CLI-07A: one code per failure. The same failure gives the same
//! `code`, exit status, `retryable` and `fixable_by` under every verb that
//! can meet it, on the command line and under every MCP tool, each hint
//! naming what that surface takes. One table gives each code its exit and
//! the defaults of the other two (`duscope_core::envelope::ERROR_TABLE`);
//! an occurrence differs only where its situation does.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Output;

use duscope_testkit::TestEnv;
use serde_json::Value;

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The error object of a run that ended with `exit`, from its envelope on
/// stdout.
fn error(out: &Output, exit: i32) -> Value {
    assert_eq!(
        out.status.code(),
        Some(exit),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert_eq!(value["ok"], false, "{value}");
    value["error"].clone()
}

/// `error`'s `code`, `retryable` and `fixable_by`.
fn fields(error: &Value) -> (String, bool, String) {
    (
        error["code"].as_str().unwrap().to_owned(),
        error["retryable"].as_bool().unwrap(),
        error["fixable_by"].as_str().unwrap().to_owned(),
    )
}

fn expect(code: &str, retryable: bool, fixable_by: &str) -> (String, bool, String) {
    (code.to_owned(), retryable, fixable_by.to_owned())
}

/// A small tree under the test's temporary directory: a file of 3,000
/// bytes, a directory holding one of 5,000, and a symbolic link to the
/// file.
fn tree(env: &TestEnv) -> PathBuf {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("dir")).unwrap();
    fs::write(root.join("a.bin"), vec![7u8; 3000]).unwrap();
    fs::write(root.join("dir/b.bin"), vec![9u8; 5000]).unwrap();
    symlink("a.bin", root.join("link")).unwrap();
    root
}

#[test]
fn p5_cli_07a_an_output_file_that_is_a_directory_is_not_retryable() {
    let env = TestEnv::new();
    let root = tree(&env);
    let out_dir = root.join("dir");
    let out = run(
        &env,
        &["top", s(&root), "-o", s(&out_dir), "--json", "--no-save"],
    );
    let error = error(&out, 1);
    // A rerun meets the same directory.
    assert_eq!(fields(&error), expect("io_error", false, "user"), "{error}");
    assert!(out_dir.join("b.bin").is_file());
}

#[test]
fn p5_cli_07a_a_refused_clean_plan_says_one_fixable_by() {
    let env = TestEnv::new();
    let root = tree(&env);
    let saved = run(&env, &["scan", s(&root), "--save", "--json"]);
    assert!(saved.status.success(), "{saved:?}");
    // A symbolic link is refused, whether it would go to the Trash or be
    // deleted: the run's error says what every refused item's own error
    // says, that the person settles it.
    let link = root.join("link");
    for extra in [&[][..], &["--permanent"][..]] {
        let mut args = vec!["clean", s(&link), "--yes", "--json"];
        args.extend(extra);
        let out = run(&env, &args);
        let error = error(&out, 1);
        assert_eq!(
            fields(&error),
            expect("refused_path", false, "user"),
            "{extra:?}: {error}"
        );
    }
    assert!(root.join("link").is_symlink());
}
