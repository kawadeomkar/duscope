//! P1-WALK-09: excludes at scan time, end to end: a golden of the scan with
//! cache, glob and ignore-file excludes, and negations in an ignore file.
//! P5-CLI-06: every exclude pattern is a glob, and a trailing `/` a check
//! that what it leaves out is a directory; a scan saved when such a pattern
//! was read as a gitignore line answers no scan run now.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::os::unix::fs::MetadataExt;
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

/// A tree of `files` (relative paths) under `env`'s temporary directory,
/// resolved, as a scan names its root.
fn tree_of(env: &TestEnv, files: &[&str]) -> PathBuf {
    let tree = env.tmp_dir().join("tree");
    for file in files {
        let path = tree.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    fs::canonicalize(tree).unwrap()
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

/// What a scan's reply left out, as `(file_count, [the directories it
/// lists as excluded, below root])`.
fn left_out(reply: &serde_json::Value, root: &Path) -> (u64, Vec<String>) {
    let below = format!("{}/", root.display());
    let mut dirs: Vec<String> = reply["scan"]["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let path = r["path"].as_str().unwrap();
            path.strip_prefix(&below).unwrap_or(path).to_owned()
        })
        .collect();
    dirs.sort();
    (reply["scan"]["file_count"].as_u64().unwrap(), dirs)
}

/// `pattern` given each way a scan takes one over `root`, with `args`
/// besides: what each scan left out, which must be the same for each.
fn left_out_by(
    env: &TestEnv,
    root: &Path,
    pattern: &str,
    args: &[&std::ffi::OsStr],
) -> (u64, Vec<String>) {
    let mut seen = None;
    for (source, name) in every_source(env, pattern) {
        let mut all: Vec<&std::ffi::OsStr> =
            source.iter().map(std::ffi::OsString::as_os_str).collect();
        all.extend(args);
        let (code, reply) = scan_reply(env, root, &all);
        assert_eq!(code, Some(0), "{name} {pattern:?}: {reply}");
        let found = left_out(&reply, root);
        if let Some(seen) = &seen {
            assert_eq!(&found, seen, "{name} {pattern:?}");
        }
        seen = Some(found);
    }
    seen.unwrap()
}

#[test]
fn p5_cli_06_braces_in_a_pattern_ending_in_a_slash_are_alternatives() {
    // A pattern ending in `/` was matched as a gitignore line, where a `{`
    // is itself: `{build,dist}/` left out nothing, silently. Every pattern
    // is a glob now, its trailing `/` a check that what it leaves out is a
    // directory: `{build,dist}/` leaves out both directories, not the file
    // `src/build`, wherever the pattern is given.
    let env = TestEnv::new();
    let tree = tree_of(
        &env,
        &[
            "build/a.o",
            "dist/b.o",
            "src/build",
            "src/main.rs",
            "{build,dist}/c.o",
            "{x/d.o",
        ],
    );
    let both = (4, vec!["build".to_owned(), "dist".to_owned()]);
    for (pattern, expected) in [
        ("{build,dist}/", both.clone()),
        ("/{build,dist}/", both.clone()),
        ("./{build,dist}//", both.clone()),
        ("**/{build,dist}/", both.clone()),
        ("{build}/", (5, vec!["build".to_owned()])),
        ("src/{a,b}/", (6, vec![])),
        // An escaped `\`, then alternatives: `\build` or `\dist`.
        (r"\\{build,dist}/", (6, vec![])),
        // Escaped, a brace is the character.
        (r"\{build,dist\}/", (5, vec!["{build,dist}".to_owned()])),
        // In a class, a brace is a member.
        ("[{]x/", (5, vec!["{x".to_owned()])),
        ("a,b/", (6, vec![])),
    ] {
        assert_eq!(
            left_out_by(&env, &tree, pattern, &[]),
            expected,
            "{pattern}"
        );
    }
    // Without the slash: either name, directories and files alike.
    let glob = scan_json(
        &env,
        &tree,
        &["--exclude".as_ref(), "{build,dist}".as_ref()],
    );
    assert_eq!(glob["scan"]["file_count"], 3, "{glob}");
    assert_eq!(glob["scan"]["excluded_count"], 3, "{glob}");
}

#[test]
fn p5_cli_06_a_line_feed_in_a_pattern_is_part_of_a_name() {
    // The patterns ending in `/` were joined as the lines of one gitignore
    // file, so a line feed in one made more than one pattern: `zz/\n!keep/`
    // took back the `keep/` an `--ignore-from` file left out, and `a\nb/`
    // left out the file `a`. Each pattern is one glob now, a line feed a
    // byte of the name it matches, from the flag and the configuration
    // alike (a file's line holds none).
    let env = TestEnv::new();
    let tree = tree_of(
        &env,
        &[
            "keep/k",
            "zz/z",
            "zz/\n!keep/n",
            "a",
            "b/f",
            "x\ny",
            "icon\r/i",
            "a\nb/f",
        ],
    );
    let ignore = env.tmp_dir().join("ignore");
    fs::write(&ignore, "keep/\n").unwrap();
    let ignoring: [&std::ffi::OsStr; 2] = ["--ignore-from".as_ref(), ignore.as_os_str()];
    for (pattern, expected) in [
        // The ignore file's `keep` stays out, and so does the directory
        // whose name holds the line feed.
        ("zz/\n!keep/", (6, vec!["keep", "zz/\n!keep"])),
        ("a\nb/", (6, vec!["a\nb", "keep"])),
        ("zz/\n/", (7, vec!["keep"])),
        ("\n/", (7, vec!["keep"])),
        ("/zz\n/", (7, vec!["keep"])),
        // A carriage return is itself too.
        ("icon\r/", (6, vec!["icon\r", "keep"])),
    ] {
        let expected = (
            expected.0,
            expected.1.iter().map(|s| (*s).to_owned()).collect(),
        );
        assert_eq!(
            left_out_by(&env, &tree, pattern, &ignoring),
            expected,
            "{pattern:?}"
        );
    }
    // A glob without the slash leaves out the file whose name holds one.
    let glob = scan_json(&env, &tree, &["--exclude".as_ref(), "x\ny".as_ref()]);
    assert_eq!(glob["scan"]["file_count"], 7, "{glob}");
    assert_eq!(glob["scan"]["excluded_count"], 1, "{glob}");
}

#[test]
fn p5_cli_06_a_trailing_slash_leaves_out_no_link_but_one_followed_to_a_directory() {
    // The walk checks the kind of what a pattern ending in `/` matches: a
    // symbolic link is not a directory, so `build/` keeps a link named
    // `build`, where `build` leaves it out; under `--follow-symlinks` a link
    // is matched as what it leads to, a directory, and left out.
    let env = TestEnv::new();
    let tree = tree_of(&env, &["real/a.o", "src/main.rs"]);
    std::os::unix::fs::symlink("real", tree.join("build")).unwrap();
    let with = |args: &[&str]| {
        let args: Vec<&std::ffi::OsStr> = args.iter().map(AsRef::as_ref).collect();
        scan_json(&env, &tree, &args)
    };
    let kept = with(&["--exclude", "build/"]);
    assert_eq!(kept["scan"]["excluded_count"], 0, "{kept}");
    let glob = with(&["--exclude", "build"]);
    assert_eq!(glob["scan"]["excluded_count"], 1, "{glob}");
    let followed = with(&["--follow-symlinks", "--exclude", "build/"]);
    assert_eq!(followed["scan"]["excluded_count"], 1, "{followed}");
    assert_eq!(left_out(&followed, &tree).1, ["build"], "{followed}");
}

/// The bytes the files and folders at `paths` take on disk, no folder's
/// contents included.
fn on_disk(paths: &[&Path]) -> u64 {
    let blocks = |path: &&Path| fs::symlink_metadata(path).unwrap().blocks();
    paths.iter().map(blocks).sum::<u64>() * 512
}

/// P5-WALK-18: under `--follow-symlinks`, a directory that an exclude leaves
/// out at one link is read through another, in whichever order the volume
/// lists the two (APFS lists `build` before `b`, `c` and `q`, and after
/// `a`): each scan counts the file, and the link left out.
#[test]
fn p5_walk_18_a_scan_reads_what_an_excluded_link_leads_to_through_another() {
    let env = TestEnv::new();
    let tree = tree_of(&env, &["out/f"]);
    let out = tree.join("out");
    fs::write(out.join("f"), vec![7; 64 << 10]).unwrap();
    let ignore = env.tmp_dir().join("ignore");
    fs::write(&ignore, "build/\n").unwrap();
    for other in ["a", "b", "c", "q"] {
        let root = tree.join(format!("with-{other}"));
        fs::create_dir(&root).unwrap();
        for name in ["build", other] {
            std::os::unix::fs::symlink("../out", root.join(name)).unwrap();
        }
        // A directory left out is listed with no bytes, its own included.
        let total = on_disk(&[&root, &out, &out.join("f")]);
        for rule in [
            ["--exclude".as_ref(), "build/".as_ref()],
            ["--ignore-from".as_ref(), ignore.as_os_str()],
        ] {
            let reply = scan_json(
                &env,
                &root,
                &["--follow-symlinks".as_ref(), rule[0], rule[1]],
            );
            let scan = &reply["scan"];
            assert_eq!(scan["total_allocated_bytes"], total, "{other}: {reply}");
            assert_eq!(scan["excluded_count"], 1, "{other}: {reply}");
            let expected = (1, vec!["build".to_owned()]);
            assert_eq!(left_out(&reply, &root), expected, "{other}: {reply}");
        }
    }
}

#[test]
fn p5_cli_06_a_pattern_ending_in_a_slash_reads_as_its_glob_reads() {
    // What gitignore could never match, a pattern ending in `/` left in
    // silently, leaving out nothing: a `\` at its end, a class never
    // closed. As a glob such a pattern fails with `usage`, as one without
    // the slash always has, from every source; and a class reads as a
    // glob's class: `\` is a member, and `[:digit:]` names no class.
    let env = TestEnv::new();
    let tree = tree_of(&env, &["a/f", "c/f", "d1/f", "d:]/f", "\\/f", "e/f"]);
    for pattern in [r"a\/", "[abc/", "[c-a]/", "a}/", "{a/", r"\{a,b}/"] {
        for (args, source) in every_source(&env, pattern) {
            let args: Vec<&std::ffi::OsStr> =
                args.iter().map(std::ffi::OsString::as_os_str).collect();
            let (code, reply) = scan_reply(&env, &tree, &args);
            assert_eq!(code, Some(2), "{source} {pattern}: {reply}");
            assert_eq!(reply["error"]["code"], "usage", "{reply}");
            let message = reply["error"]["message"].as_str().unwrap();
            assert!(
                message.starts_with(&format!("{source} {pattern:?}: ")),
                "{message}"
            );
        }
    }
    let names = |names: &[&str]| names.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    for (pattern, expected) in [
        (r"[a\]/", (4, names(&["\\", "a"]))),
        ("d[[:digit:]]/", (5, names(&["d:]"]))),
        ("[[:foo:]]/", (6, vec![])),
        ("[!a-d]/", (4, names(&["\\", "e"]))),
    ] {
        assert_eq!(
            left_out_by(&env, &tree, pattern, &[]),
            expected,
            "{pattern}"
        );
    }
}

/// The saved options of scan `id` in `env`'s index directory.
fn saved_options(env: &TestEnv, id: &str) -> serde_json::Value {
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    let db = rusqlite::Connection::open(file).unwrap();
    let text: String = db
        .query_row(
            "SELECT value FROM scan_meta WHERE key = 'options'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

/// Scan `id`'s saved options made those an earlier duscope wrote, which
/// read a pattern ending in `/` as a gitignore line: without the dialect.
fn saved_as_before(env: &TestEnv, id: &str) {
    let mut options = saved_options(env, id);
    assert_eq!(options["exclude_dialect"], "glob", "{options}");
    options.as_object_mut().unwrap().remove("exclude_dialect");
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    let db = rusqlite::Connection::open(file).unwrap();
    db.execute(
        "UPDATE scan_meta SET value = ?1 WHERE key = 'options'",
        [options.to_string()],
    )
    .unwrap();
}

#[test]
fn p5_cli_06_a_scan_saved_when_a_trailing_slash_read_otherwise_answers_no_scan_now() {
    // A scan saved by an earlier duscope holds the options a scan takes now,
    // `{build,dist}/` among them, but read that pattern as a gitignore line
    // and left out neither directory. Its options lack the dialect a scan
    // now saves beside a pattern ending in `/` or an `--exclude-from` file,
    // so `scan --reuse` scans again, and a list verb takes it for no scan of
    // its own options; a scan saved now answers both.
    let env = TestEnv::new();
    let tree = tree_of(&env, &["build/a.o", "dist/b.o", "src/main.rs"]);
    let list = env.tmp_dir().join("list");
    fs::write(&list, "*.o\n").unwrap();
    let config = env.tmp_dir().join("config.toml");
    fs::write(&config, "[excludes]\npatterns = [\"{build,dist}/\"]\n").unwrap();
    let flag = ["--exclude".to_owned(), "{build,dist}/".to_owned()];
    let from = [
        "--exclude-from".to_owned(),
        list.to_string_lossy().into_owned(),
    ];
    let configured = ["--config".to_owned(), config.to_string_lossy().into_owned()];
    let run = |verb: &[&str], args: &[String]| {
        let out = duscope(&env)
            .args(verb)
            .args(args)
            .arg("--json")
            .arg(&tree)
            .output()
            .unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        (out.status.code(), reply)
    };
    // `--exclude` is `scan`'s own; a list verb's `--exclude` filters its
    // rows, so a list verb is asked only of the walk's sources.
    for (args, lists) in [
        (&flag[..], false),
        (&from[..], true),
        (&configured[..], true),
    ] {
        let (code, saved) = run(&["scan", "--save"], args);
        assert_eq!(code, Some(0), "{args:?}: {saved}");
        let id = saved["scan"]["id"].as_str().unwrap().to_owned();
        // Saved now, it answers: `--reuse` prints it, and a list verb that
        // may not scan reads it.
        let (_, reused) = run(&["scan", "--reuse", "1d"], args);
        assert_eq!(reused["scan"]["id"], id.as_str(), "{args:?}: {reused}");
        if lists {
            let (code, top) = run(&["top", "--no-scan"], args);
            assert_eq!(code, Some(0), "{args:?}: {top}");
            assert_eq!(top["scan"]["id"], id.as_str(), "{args:?}: {top}");
        }
        // Saved before: `--reuse` scans the tree again, and leaves out both
        // directories; a list verb finds no scan of its options.
        saved_as_before(&env, &id);
        let (code, again) = run(&["scan", "--reuse", "1d"], args);
        assert_eq!(code, Some(0), "{args:?}: {again}");
        assert_eq!(again["scan"]["id"], serde_json::Value::Null, "{again}");
        if lists {
            let (code, top) = run(&["top", "--no-scan"], args);
            assert_eq!(code, Some(3), "{args:?}: {top}");
            assert_eq!(top["error"]["code"], "scan_not_found", "{top}");
        }
        fs::remove_file(env.index_dir().join("scans").join(format!("{id}.db"))).unwrap();
    }
    // The options of a scan with no pattern ending in `/` and no file of
    // patterns are saved as an earlier duscope saved them, and either
    // answers for the other.
    let (_, saved) = run(&["scan", "--save", "--exclude", "*.o"], &[]);
    let options = saved_options(&env, saved["scan"]["id"].as_str().unwrap());
    assert_eq!(options.get("exclude_dialect"), None, "{options}");
    assert_eq!(options["excludes"], serde_json::json!(["*.o"]), "{options}");
}

#[test]
fn p5_cli_06_a_rescan_of_a_scan_saved_when_a_trailing_slash_read_otherwise_reads_it_whole() {
    // `rescan` scans again with a saved scan's options, each pattern read
    // as a glob: a scan saved with `{build,dist}/` by an earlier duscope,
    // which left out neither, is rescanned leaving out both, never refused,
    // and saved with the dialect. Where a change history would let it read
    // only what changed, it reads the whole tree, giving `options_changed`,
    // and `--incremental` fails rather than read it.
    let env = TestEnv::new();
    let tree = tree_of(&env, &["build/a.o", "dist/b.o", "src/main.rs"]);
    let config = env.tmp_dir().join("config.toml");
    fs::write(&config, "[excludes]\npatterns = [\"{build,dist}/\"]\n").unwrap();
    let history = duscope_walk::fsevents::current_event_id().is_some();
    for source in [
        ["--exclude", "{build,dist}/"],
        ["--config", config.to_str().unwrap()],
    ] {
        let saved = scan_json(
            &env,
            &tree,
            &["--save".as_ref(), source[0].as_ref(), source[1].as_ref()],
        );
        let id = saved["scan"]["id"].as_str().unwrap().to_owned();
        saved_as_before(&env, &id);
        let rescan = |args: &[&str]| {
            duscope(&env)
                .arg("rescan")
                .args(args)
                .args(["--json", "--scan", &id])
                .output()
                .unwrap()
        };
        let incremental = rescan(&["--incremental"]);
        let reply: serde_json::Value = serde_json::from_slice(&incremental.stdout).unwrap();
        assert_eq!(incremental.status.code(), Some(2), "{reply}");
        assert_eq!(reply["error"]["code"], "not_available", "{reply}");
        let message = reply["error"]["message"].as_str().unwrap();
        assert_eq!(
            message.contains("as gitignore lines, not as globs"),
            history,
            "{message}"
        );
        let whole = rescan(&[]);
        assert!(whole.status.success(), "{whole:?}");
        let reply: serde_json::Value = serde_json::from_slice(&whole.stdout).unwrap();
        assert_eq!(
            left_out(&reply, &tree),
            (1, vec!["build".to_owned(), "dist".to_owned()]),
            "{reply}"
        );
        let reason = if history { "options_changed" } else { "" };
        assert_eq!(
            reply["scan"]["fallback_reason"]
                .as_str()
                .unwrap_or_default(),
            reason,
            "{reply}"
        );
        let child = reply["scan"]["id"].as_str().unwrap();
        assert_eq!(saved_options(&env, child)["exclude_dialect"], "glob");
        // The rescan, saved now, is no reason for its own rescan to read
        // the whole tree.
        let next = duscope(&env)
            .args(["rescan", "--incremental", "--json", "--scan", child])
            .output()
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&next.stdout).contains("as gitignore lines"),
            "{next:?}"
        );
    }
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
