//! P5-CLI-07C: the index directory is resolved once, before the verb runs:
//! `--index-dir` (which holds `DUSCOPE_INDEX_DIR` and the configuration's
//! `index_dir`), else the default under `XDG_CACHE_HOME` or `HOME`. With
//! none, a verb that needs one (to look a saved scan up, to save one it was
//! asked to save, for the handles' key) refuses `usage`, exit 2, before any
//! walk or read; a verb that saves only as a bonus answers, and saves
//! nothing; and a verb whose index files are all named needs none.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use duscope_testkit::TestEnv;
use serde_json::Value;

/// The message of every refusal for want of an index directory.
const MESSAGE: &str =
    "no index directory: neither HOME nor XDG_CACHE_HOME names an absolute directory";

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A command with no index directory: neither `HOME`, `XDG_CACHE_HOME` nor
/// `DUSCOPE_INDEX_DIR`, and no configuration file, so nothing names one.
fn bare(env: &TestEnv, args: &[&str]) -> Command {
    let mut cmd = env.cmd();
    cmd.args(args)
        .args(["--config", "none"])
        .env_remove("HOME")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("DUSCOPE_INDEX_DIR")
        .stdin(Stdio::null());
    cmd
}

fn run_bare(env: &TestEnv, args: &[&str]) -> Output {
    bare(env, args).output().unwrap()
}

/// A small tree under the test's temporary directory, outside the working
/// directory.
fn tree(env: &TestEnv) -> PathBuf {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("dir")).unwrap();
    fs::write(root.join("a.bin"), vec![7u8; 3000]).unwrap();
    fs::write(root.join("dir/b.bin"), vec![9u8; 5000]).unwrap();
    root
}

/// Scans `root` and saves it in the test's own index directory: the index
/// file.
fn saved(env: &TestEnv, root: &Path) -> PathBuf {
    let out = env
        .cmd()
        .args(["scan", s(root), "--save", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = envelope["scan"]["id"].as_str().unwrap();
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    assert!(file.is_file(), "{}", file.display());
    file
}

/// Every path under `dir`, relative to it.
fn listing(dir: &Path) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(at) = stack.pop() {
        for entry in fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            found.insert(path.strip_prefix(dir).unwrap().to_owned());
            if path.is_dir() && !path.is_symlink() {
                stack.push(path);
            }
        }
    }
    found
}

/// The JSON value on `out`'s stdout, which `line` wrote.
fn value(out: &Output, line: &[&str]) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{line:?}: {e}: {}\n{}",
            text(&out.stdout),
            text(&out.stderr)
        )
    })
}

/// `out` is the one refusal, under `--json`: exit 2, `usage` with the one
/// message, `usage`'s defaults, and a hint naming `verb` and
/// `--index-dir`.
fn refused(out: &Output, verb: &str, line: &[&str]) {
    assert_eq!(
        out.status.code(),
        Some(2),
        "{line:?}\n{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let envelope = value(out, line);
    assert_eq!(envelope["ok"], false, "{line:?}: {envelope}");
    let error = &envelope["error"];
    assert_eq!(error["code"], "usage", "{line:?}: {envelope}");
    assert_eq!(error["message"], MESSAGE, "{line:?}: {envelope}");
    assert_eq!(
        error["hint"],
        format!("Run duscope {verb} with --index-dir naming the directory"),
        "{line:?}: {envelope}"
    );
    assert_eq!(error["retryable"], false, "{line:?}: {envelope}");
    assert_eq!(error["fixable_by"], "agent", "{line:?}: {envelope}");
}

/// `line` with no index directory, which answers: its envelope.
fn answered(env: &TestEnv, line: &[&str]) -> Value {
    let out = run_bare(env, line);
    assert!(
        out.status.success(),
        "{line:?}\n{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let envelope = value(&out, line);
    assert_eq!(envelope["ok"], true, "{line:?}: {envelope}");
    envelope
}

#[test]
fn p5_cli_07c_with_no_index_directory_a_verb_that_needs_one_refuses_before_any_walk() {
    let env = TestEnv::new();
    let work = env.work_dir();
    // Nothing is at either: a walk, a stat or a read of one would fail
    // exit 3 (or `io_error`, exit 1, for import's file), so exit 2 says the
    // refusal came first.
    let missing = work.join("missing");
    let missing = s(&missing);
    let missing_db = work.join("missing.db");
    let missing_db = s(&missing_db);
    let before = listing(&work);
    let lines: Vec<(&str, Vec<&str>)> = vec![
        ("scans", vec!["scans"]),
        ("scans", vec!["scans", "--prune"]),
        ("scans", vec!["scans", "--check", "3f9a"]),
        ("rescan", vec!["rescan", missing]),
        // A rescan saves what it reads, wherever the scan it renews is.
        (
            "rescan",
            vec!["rescan", "--scan", missing_db, "--trust", missing_db],
        ),
        ("diff", vec!["diff", "3f9a", "4b2c"]),
        (
            "diff",
            vec!["diff", missing_db, "latest", "--trust", missing_db],
        ),
        ("clean", vec!["clean", missing, "--dry-run"]),
        (
            "clean",
            vec!["clean", "--scan", "3f9a", missing, "--dry-run"],
        ),
        (
            "clean",
            vec!["clean", "--from", "not-a-handle", "--dry-run"],
        ),
        ("explain", vec!["explain", "--errors", "latest"]),
        ("explain", vec!["explain", "--errors", "3f9a"]),
        ("explain", vec!["explain", missing, "--scan", "3f9a"]),
        ("explain", vec!["explain", missing, "--scan", "latest"]),
        ("top", vec!["top", missing, "--scan", "3f9a"]),
        ("top", vec!["top", missing, "--scan", "latest"]),
        ("tree", vec!["tree", missing, "--no-scan"]),
        ("summary", vec!["summary", missing, "--scan", "3f9a"]),
        ("by-type", vec!["by-type", missing, "--no-scan"]),
        (
            "query",
            vec!["query", "--sql", "SELECT 1", missing, "--scan", "3f9a"],
        ),
        ("schema", vec!["schema", missing, "--scan", "3f9a"]),
        ("schema", vec!["schema", missing, "--scan", "latest"]),
        ("scan", vec!["scan", missing, "--save"]),
        ("scan", vec![missing, "--save"]),
        ("scan", vec!["scan", "-i", missing, "--save"]),
        ("import", vec!["import", missing_db]),
    ];
    for (verb, line) in &lines {
        let mut args = line.clone();
        args.push("--json");
        refused(&run_bare(&env, &args), verb, line);
    }
    // --plain: the same failure, as two lines on stderr.
    let out = run_bare(&env, &["scans", "--plain"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert_eq!(
        text(&out.stderr),
        format!(
            "duscope: {MESSAGE}\nhint: Run duscope scans with --index-dir naming the directory\n"
        )
    );
    // The MCP server refuses as it starts, on stderr, its stdout the
    // protocol's: no tool call can meet a missing index directory, since
    // each runs its verb with the server's.
    let out = run_bare(&env, &["mcp", "--roots", missing]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert_eq!(
        text(&out.stderr),
        format!(
            "duscope: {MESSAGE}\nhint: Run duscope mcp with --index-dir naming the directory\n"
        )
    );
    assert_eq!(listing(&work), before);
}

#[test]
fn p5_cli_07c_diff_of_two_trusted_files_needs_no_index_directory() {
    let env = TestEnv::new();
    let root = tree(&env);
    let old = saved(&env, &root);
    fs::write(root.join("dir/c.bin"), vec![1u8; 8000]).unwrap();
    let new = saved(&env, &root);
    let before = listing(&env.work_dir());
    let (old, new) = (s(&old), s(&new));
    let envelope = answered(
        &env,
        &["diff", old, new, "--trust", old, "--trust", new, "--json"],
    );
    let added: Vec<&str> = envelope["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["change"] == "added")
        .map(|row| row["path"].as_str().unwrap())
        .collect();
    assert_eq!(added, [s(&root.join("dir/c.bin"))], "{envelope}");
    // Untrusted, a file outside every index directory is still refused.
    let out = run_bare(&env, &["diff", old, new, "--json"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let error = value(&out, &["diff"]);
    assert_eq!(error["error"]["code"], "untrusted_index", "{error}");
    assert_eq!(listing(&env.work_dir()), before);
}

#[test]
fn p5_cli_07c_with_no_index_directory_a_bonus_saver_answers() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = s(&root);
    let work = env.work_dir();
    let before = listing(&work);
    let tree_before = listing(Path::new(root));
    let lines: Vec<Vec<&str>> = vec![
        vec!["top", root, "--json"],
        vec!["tree", root, "--json"],
        vec!["by-type", root, "--json"],
        vec!["stale", root, "--json"],
        vec!["caches", root, "--json"],
        vec!["summary", root, "--json"],
        vec![
            "query",
            "--sql",
            "SELECT count(*) AS n FROM files",
            root,
            "--json",
        ],
    ];
    for line in &lines {
        let envelope = answered(&env, line);
        assert!(envelope["scan"]["id"].is_null(), "{line:?}: {envelope}");
    }
    // The verbs that write a file for another program.
    let out = run_bare(&env, &["render", root, "--format", "svg"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).trim_end().ends_with("</svg>"));
    let out = run_bare(&env, &["export", root, "--format", "ncdu"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).starts_with('['), "{}", text(&out.stdout));
    // Nothing saved, here or anywhere a relative directory would be.
    assert_eq!(listing(&work), before);
    assert_eq!(listing(Path::new(root)), tree_before);
}

/// P5-CLI-07B, on 07C's bonus savers above: with no index directory each
/// answers with `index_not_saved`, which says why, and `scan.id` null;
/// `render` and `export` say so on stderr. Under `--no-save` nothing is
/// said of it.
#[test]
fn p5_cli_07b_with_no_index_directory_a_bonus_saver_warns() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = s(&root);
    let message = format!("the scan was not saved: {MESSAGE}");
    let hint = |verb: &str| {
        format!(
            "Run duscope {verb} with --index-dir naming a directory to save the scan, or with \
             --no-save"
        )
    };
    let lines: Vec<(&str, Vec<&str>)> = vec![
        ("top", vec!["top", root, "--json"]),
        ("tree", vec!["tree", root, "--json"]),
        ("by-type", vec!["by-type", root, "--json"]),
        ("stale", vec!["stale", root, "--json"]),
        ("caches", vec!["caches", root, "--json"]),
        ("summary", vec!["summary", root, "--json"]),
        (
            "query",
            vec![
                "query",
                "--sql",
                "SELECT count(*) AS n FROM files",
                root,
                "--json",
            ],
        ),
    ];
    for (verb, line) in &lines {
        let envelope = answered(&env, line);
        assert!(envelope["scan"]["id"].is_null(), "{line:?}: {envelope}");
        let warnings = envelope["warnings"].as_array().unwrap();
        let warning = warnings
            .iter()
            .find(|w| w["code"] == "index_not_saved")
            .unwrap_or_else(|| panic!("{line:?}: {envelope}"));
        assert_eq!(warning["message"], message.as_str(), "{line:?}: {envelope}");
        assert_eq!(warning["hint"], hint(verb), "{line:?}: {envelope}");
        let mut quiet = line.clone();
        quiet.push("--no-save");
        let envelope = answered(&env, &quiet);
        let codes: Vec<&str> = envelope["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["code"].as_str().unwrap())
            .collect();
        assert!(!codes.contains(&"index_not_saved"), "{quiet:?}: {envelope}");
    }
    for (verb, format) in [("render", "svg"), ("export", "ncdu")] {
        let out = run_bare(&env, &[verb, root, "--format", format]);
        assert!(out.status.success(), "{}", text(&out.stderr));
        let err = text(&out.stderr);
        assert!(
            err.contains(&format!("warning: {message}")),
            "{verb}: {err}"
        );
        assert!(
            err.contains(&format!("hint: {}", hint(verb))),
            "{verb}: {err}"
        );
    }
}

#[test]
fn p5_cli_07c_a_needs_none_verb_runs_with_no_index_directory() {
    let env = TestEnv::new();
    let root = tree(&env);
    let file = saved(&env, &root);
    let (root, file) = (s(&root), s(&file));
    let work = env.work_dir();
    let before = listing(&work);
    // scan without --save: nothing to save, so no id.
    let scan = answered(&env, &["scan", root, "--json"]);
    assert!(scan["scan"]["id"].is_null(), "{scan}");
    // schema without --scan: no saved scan to count the rows of.
    let schema = answered(&env, &["schema", root, "--json"]);
    assert!(schema["scan"].is_null(), "{schema}");
    // explain PATH answers from a stat, with no handle without a key: the
    // newest scan, which it looks for unasked, there is nowhere to find.
    let explain = answered(&env, &["explain", root, "--json"]);
    assert!(explain["scan"].is_null(), "{explain}");
    assert!(explain["result"]["handle"].is_null(), "{explain}");
    // An index file --trust names, whichever verb reads it.
    let explained = answered(
        &env,
        &["explain", root, "--scan", file, "--trust", file, "--json"],
    );
    assert!(explained["scan"]["id"].is_string(), "{explained}");
    answered(
        &env,
        &["explain", "--errors", file, "--trust", file, "--json"],
    );
    answered(
        &env,
        &[
            "top",
            "--scan",
            file,
            "--trust",
            file,
            "--no-scan",
            "--json",
        ],
    );
    answered(
        &env,
        &["schema", root, "--scan", file, "--trust", file, "--json"],
    );
    // agent writes its briefing.
    let out = run_bare(&env, &["agent"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(!out.stdout.is_empty());
    assert_eq!(listing(&work), before);
}
