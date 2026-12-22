//! P1-WALK-09: excludes at scan time, end to end: a golden of the scan with
//! cache, glob and ignore-file excludes, and negations in an ignore file.
//! P5-CLI-06: what a pattern ending in `/`, read as a gitignore line, may
//! hold.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use duscope_testkit::{TestEnv, golden, normalize};

fn duscope(env: &TestEnv) -> Command {
    Command::from_std(env.cmd())
}

#[test]
fn p1_walk_09_excluded_subtrees_leave_the_totals_and_are_recorded() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().path("home/Projects")).unwrap();
    let ignore = env.tmp_dir().join("ignore");
    fs::write(&ignore, "*.json\n!package.json\n").unwrap();
    let out = duscope(&env)
        .args([
            "scan",
            "--json",
            "--threads",
            "4",
            "--exclude-caches",
            "--exclude",
            "*.lock",
        ])
        .arg("--ignore-from")
        .arg(&ignore)
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let os = std::env::consts::OS;
    golden(
        &format!("scan_json_excludes@{os}.snap"),
        &normalize(&stdout, &root),
    );
    // The excluded subtrees are gone from the totals.
    let excluded: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let full: serde_json::Value = serde_json::from_slice(
        &duscope(&env)
            .args(["scan", "--json", "--threads", "4"])
            .arg(&root)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let total = |e: &serde_json::Value| e["scan"]["total_allocated_bytes"].as_u64().unwrap();
    assert!(total(&excluded) * 10 < total(&full));
    let records = excluded["scan"]["excluded"].as_array().unwrap();
    assert!(records.iter().any(|r| r["path"]
        == format!("{}/npm-app/node_modules", root.display())
        && r["reason"] == "excluded_cache"));
}

#[test]
fn p1_walk_09_ignore_from_honours_negations() {
    let env = TestEnv::new();
    let tree = env.tmp_dir().join("tree");
    for file in [
        "a.log",
        "keep.log",
        "sub/b.log",
        "sub/keep.log",
        "sub/notes.txt",
    ] {
        let path = tree.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    let ignore = env.tmp_dir().join("ignore");
    fs::write(&ignore, "*.log\n!keep.log\n").unwrap();
    let out = duscope(&env)
        .args(["scan", "--json", "--ignore-from"])
        .arg(&ignore)
        .arg(&tree)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // keep.log twice and notes.txt are counted; a.log and b.log are not.
    assert_eq!(envelope["scan"]["file_count"], 3);
    assert_eq!(envelope["scan"]["excluded_count"], 2);
    // Files left out leave no directory record.
    assert_eq!(envelope["scan"]["excluded"], serde_json::json!([]));
    // A missing ignore file is a usage error.
    duscope(&env)
        .args(["scan", "--ignore-from", "/nonexistent/ignore"])
        .arg(&tree)
        .assert()
        .code(2);
}

#[test]
fn p1_walk_09_a_pattern_naming_nothing_is_refused_and_dot_slash_anchors() {
    let env = TestEnv::new();
    let tree = env.tmp_dir().join("tree");
    for file in ["build/a.o", "src/build/b.o", "src/main.rs"] {
        let path = tree.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    for pattern in ["", "/", "//", ".", "./"] {
        duscope(&env)
            .args(["scan", "--json", "--exclude", pattern])
            .arg(&tree)
            .assert()
            .code(2);
    }
    // Anchored at the root: build/ is left out, src/build/ is not.
    for pattern in ["/build", "./build", "//build", "./build/"] {
        let out = duscope(&env)
            .args(["scan", "--json", "--exclude", pattern])
            .arg(&tree)
            .output()
            .unwrap();
        assert!(out.status.success(), "{pattern}");
        let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(envelope["scan"]["file_count"], 2, "{pattern}");
    }
}

#[test]
fn p1_walk_09_exclude_from_skips_comments_blank_lines_and_crlf() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().path("home/Projects")).unwrap();
    let full = scan_json(&env, &root, &[]);
    // A comment, a blank line, a CRLF line, a pattern with blanks around
    // it and an anchored one: the same as the two patterns on the command
    // line.
    let list = env.tmp_dir().join("excludes");
    fs::write(
        &list,
        "# build output\r\n\r\n*.lock\r\n   /npm-app/node_modules   \n#/rust-app\n",
    )
    .unwrap();
    let from_file = scan_json(&env, &root, &["--exclude-from".as_ref(), list.as_os_str()]);
    let on_line = scan_json(
        &env,
        &root,
        &[
            "--exclude".as_ref(),
            "*.lock".as_ref(),
            "--exclude".as_ref(),
            "/npm-app/node_modules".as_ref(),
        ],
    );
    for key in ["total_allocated_bytes", "file_count", "excluded_count"] {
        assert_eq!(from_file["scan"][key], on_line["scan"][key], "{key}");
    }
    assert!(from_file["scan"]["excluded_count"].as_u64().unwrap() >= 2);
    assert!(
        from_file["scan"]["total_allocated_bytes"].as_u64().unwrap()
            < full["scan"]["total_allocated_bytes"].as_u64().unwrap()
    );
    // The commented-out pattern excluded nothing.
    let records = from_file["scan"]["excluded"].as_array().unwrap();
    assert!(
        records
            .iter()
            .all(|r| !r["path"].as_str().unwrap().ends_with("rust-app"))
    );
}

#[test]
fn p1_walk_09_a_trailing_slash_leaves_out_directories_only() {
    let env = TestEnv::new();
    let tree = env.tmp_dir().join("tree");
    // A directory and a file of the same name, at two depths.
    for file in ["build/a.o", "src/build", "src/main.rs"] {
        let path = tree.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    let with = |pattern: &str| scan_json(&env, &tree, &["--exclude".as_ref(), pattern.as_ref()]);
    // build/: the directory is left out, the file named build is not.
    let dirs = with("build/");
    assert_eq!(dirs["scan"]["file_count"], 2);
    assert_eq!(dirs["scan"]["excluded_count"], 1);
    // build: both are.
    let both = with("build");
    assert_eq!(both["scan"]["file_count"], 1);
    assert_eq!(both["scan"]["excluded_count"], 2);
}

/// A tree of `files` (relative paths) under `env`'s temporary directory.
fn tree_of(env: &TestEnv, files: &[&str]) -> PathBuf {
    let tree = env.tmp_dir().join("tree");
    for file in files {
        let path = tree.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    tree
}

/// The exit code and the JSON reply of `scan --json` over `root` with
/// `args`, a failure's included.
fn scan_reply(
    env: &TestEnv,
    root: &Path,
    args: &[&std::ffi::OsStr],
) -> (Option<i32>, serde_json::Value) {
    let out = duscope(env)
        .args(["scan", "--json"])
        .args(args)
        .arg(root)
        .output()
        .unwrap();
    let reply = serde_json::from_slice(&out.stdout).unwrap_or_default();
    (out.status.code(), reply)
}

/// For `pattern`, the same pattern given each way a scan takes one: the
/// flag, a line of an `--exclude-from` file, and the configuration's
/// `[excludes]` (a TOML basic string, so a line feed is `\n`); with the
/// name each failure gives its source.
fn every_source(env: &TestEnv, pattern: &str) -> Vec<(Vec<std::ffi::OsString>, &'static str)> {
    let list = env.tmp_dir().join("excludes");
    fs::write(&list, format!("{pattern}\n")).unwrap();
    let config = env.tmp_dir().join("config.toml");
    let quoted = serde_json::to_string(pattern).unwrap();
    fs::write(&config, format!("[excludes]\npatterns = [{quoted}]\n")).unwrap();
    let mut sources = vec![
        (vec!["--exclude".into(), pattern.into()], "--exclude"),
        (
            vec!["--config".into(), config.into_os_string()],
            "the configuration's [excludes]",
        ),
    ];
    // A file's line holds no line feed.
    if !pattern.contains('\n') {
        sources.push((
            vec!["--exclude-from".into(), list.into_os_string()],
            "--exclude-from",
        ));
    }
    sources
}

#[test]
fn p5_cli_06_a_brace_in_a_pattern_ending_in_a_slash_is_refused() {
    // A pattern ending in `/` is matched as a gitignore line, where a `{`
    // is itself, not the start of a glob's alternatives: `{build,dist}/`
    // left out nothing, silently, where `{build,dist}` leaves out both.
    // Such a pattern fails with `usage`, wherever it is given; an escaped
    // `\{` is the character.
    let env = TestEnv::new();
    let tree = tree_of(
        &env,
        &[
            "build/a.o",
            "dist/b.o",
            "src/build",
            "src/main.rs",
            "{build,dist}/c.o",
        ],
    );
    for pattern in [
        "{build,dist}/",
        "/{build,dist}/",
        "./{build,dist}//",
        "**/{build,dist}/",
        "src/{a,b}/",
        "{build}/",
        r"\\{build,dist}/",
        "[{]x/",
    ] {
        for (args, source) in every_source(&env, pattern) {
            let args: Vec<&std::ffi::OsStr> =
                args.iter().map(std::ffi::OsString::as_os_str).collect();
            let (code, reply) = scan_reply(&env, &tree, &args);
            assert_eq!(code, Some(2), "{source} {pattern}: {reply}");
            assert_eq!(reply["error"]["code"], "usage", "{reply}");
            let message = reply["error"]["message"].as_str().unwrap();
            assert_eq!(
                message,
                format!(
                    "{source} {pattern:?}: the pattern ends in `/`, so it is matched as a \
                     gitignore line, where a `{{` is no alternation"
                ),
            );
            assert!(
                reply["error"]["hint"].as_str().unwrap().contains(r"\{"),
                "{reply}"
            );
        }
    }
    // Escaped, a brace is the character: the directory of that name alone
    // is left out.
    let literal = scan_json(
        &env,
        &tree,
        &["--exclude".as_ref(), r"\{build,dist}/".as_ref()],
    );
    assert_eq!(literal["scan"]["file_count"], 4, "{literal}");
    assert_eq!(literal["scan"]["excluded_count"], 1, "{literal}");
    let excluded = literal["scan"]["excluded"][0]["path"].as_str().unwrap();
    assert!(excluded.ends_with("/{build,dist}"), "{excluded}");
    // Without the slash it is a glob: either name, directories and files
    // alike.
    let glob = scan_json(
        &env,
        &tree,
        &["--exclude".as_ref(), "{build,dist}".as_ref()],
    );
    assert_eq!(glob["scan"]["file_count"], 2, "{glob}");
    assert_eq!(glob["scan"]["excluded_count"], 3, "{glob}");
    // A `}` or a `,` alone opens nothing: as in gitignore, each is itself.
    for pattern in ["a,b/", "a}/"] {
        let (code, reply) = scan_reply(&env, &tree, &["--exclude".as_ref(), pattern.as_ref()]);
        assert_eq!(code, Some(0), "{pattern}: {reply}");
    }
}

#[test]
fn p5_cli_06_a_line_feed_in_a_pattern_ending_in_a_slash_is_refused() {
    // The patterns ending in `/` were joined as the lines of one gitignore
    // file, so a line feed in one made more than one pattern: `zz/\n!keep/`
    // took back the `keep/` an `--ignore-from` file left out, and `a\nb/`
    // left out the file `a`. Such a pattern fails with `usage`, from the
    // flag and the configuration alike (a file's line holds none).
    let env = TestEnv::new();
    let tree = tree_of(
        &env,
        &["keep/k", "zz/z", "a", "b/f", "other/o", "x\ny", "icon\r/i"],
    );
    let ignore = env.tmp_dir().join("ignore");
    fs::write(&ignore, "keep/\n").unwrap();
    for pattern in ["zz/\n!keep/", "a\nb/", "zz/\n/", "\n/", "/zz\n/"] {
        for (args, source) in every_source(&env, pattern) {
            let mut args: Vec<&std::ffi::OsStr> =
                args.iter().map(std::ffi::OsString::as_os_str).collect();
            args.extend(["--ignore-from".as_ref(), ignore.as_os_str()]);
            let (code, reply) = scan_reply(&env, &tree, &args);
            assert_eq!(code, Some(2), "{source} {pattern:?}: {reply}");
            assert_eq!(reply["error"]["code"], "usage", "{reply}");
            assert_eq!(
                reply["error"]["message"],
                format!(
                    "{source} {pattern:?}: the pattern ends in `/`, so it is matched as a \
                     gitignore line, which holds no line feed"
                ),
            );
        }
    }
    // The two as patterns of their own: `!keep/` names a directory called
    // `!keep`, and `keep` stays left out by the ignore file.
    let two = scan_json(
        &env,
        &tree,
        &[
            "--ignore-from".as_ref(),
            ignore.as_os_str(),
            "--exclude".as_ref(),
            "zz/".as_ref(),
            "--exclude".as_ref(),
            "!keep/".as_ref(),
        ],
    );
    assert_eq!(two["scan"]["file_count"], 5, "{two}");
    assert_eq!(two["scan"]["excluded_count"], 2, "{two}");
    // A glob is matched as written, a line feed and all: it leaves out the
    // name that holds one.
    let glob = scan_json(&env, &tree, &["--exclude".as_ref(), "x\ny".as_ref()]);
    assert_eq!(glob["scan"]["file_count"], 6, "{glob}");
    assert_eq!(glob["scan"]["excluded_count"], 1, "{glob}");
    // A carriage return is no line break to gitignore within a line: it
    // matches itself.
    let cr = scan_json(&env, &tree, &["--exclude".as_ref(), "icon\r/".as_ref()]);
    assert_eq!(cr["scan"]["file_count"], 6, "{cr}");
    assert_eq!(cr["scan"]["excluded_count"], 1, "{cr}");
}

/// The JSON envelope of `scan` over `root` with `args`.
fn scan_json(env: &TestEnv, root: &Path, args: &[&std::ffi::OsStr]) -> serde_json::Value {
    let out = duscope(env)
        .args(["scan", "--json"])
        .args(args)
        .arg(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
