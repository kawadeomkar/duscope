//! P5-CLI-07A: one code per failure. The same failure gives the same
//! `code`, exit status, `retryable` and `fixable_by` under every verb that
//! can meet it, on the command line and under every MCP tool, each hint
//! naming what that surface takes. One table gives each code its exit and
//! the defaults of the other two (`duscope_core::envelope::ERROR_TABLE`);
//! an occurrence differs only where its situation does.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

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

/// The tree the sweep reads: `locked/f`, under `locked/`, mode 000 once
/// made. Dropped, it puts the mode back.
struct Sweep {
    locked: PathBuf,
}

impl Sweep {
    /// The tree, or `None` (with the reason on stderr) where mode 000 does
    /// not keep this process out: under root.
    fn new(env: &TestEnv) -> Option<Sweep> {
        if !env.fixtures().unreadable_effective() {
            duscope_testkit::skip("running as root, the mode-000 directory is readable");
            return None;
        }
        let root = fs::canonicalize(env.tmp_dir()).unwrap().join("sweep");
        let locked = root.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("f"), b"f").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        Some(Sweep { locked })
    }

    /// A path a `stat` is denied: under the mode-000 directory.
    fn denied(&self) -> PathBuf {
        self.locked.join("f")
    }
}

impl Drop for Sweep {
    /// Mode 0755 back, so that the environment's cleanup removes the tree.
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.locked, fs::Permissions::from_mode(0o755));
    }
}

/// The command-line routes to a path: each verb that stats or walks the
/// path it is given, with its arguments before the path and after it.
/// Left out: `view`, which without a terminal answers `usage` first;
/// `rescan`, whose "no saved scan holds" is another failure, about the
/// saved scans; `clean`, whose items a saved scan must hold first, and
/// which has no run without a path to suggest: its own test,
/// `p5_cli_07a_clean_answers_a_missing_or_denied_item_as_every_verb_does`.
const ROUTES: [(&str, &[&str]); 10] = [
    ("scan", &["scan"]),
    // The form without a verb, which scans.
    ("scan", &[]),
    ("top", &["top"]),
    ("tree", &["tree"]),
    ("by-type", &["by-type"]),
    ("stale", &["stale"]),
    ("caches", &["caches"]),
    ("summary", &["summary"]),
    ("explain", &["explain"]),
    ("schema", &["schema"]),
];

/// `verb`'s answer for `path`, from `ROUTES`' arguments, under `--json`.
fn route(env: &TestEnv, before: &[&str], path: &Path) -> Output {
    let mut args = before.to_vec();
    args.extend([s(path), "--json"]);
    run(env, &args)
}

/// The two verbs that write a file of their own, which take no `--json`:
/// their answer on stderr, the message and the hint.
fn file_routes(env: &TestEnv, path: &Path) -> Vec<(&'static str, Output)> {
    let out = fs::canonicalize(env.tmp_dir()).unwrap();
    let svg = out.join("treemap.svg");
    let ncdu = out.join("tree.ncdu.json");
    vec![
        (
            "render",
            run(env, &["render", s(path), "--format", "svg", "-o", s(&svg)]),
        ),
        (
            "export",
            run(
                env,
                &["export", s(path), "--format", "ncdu", "-o", s(&ncdu)],
            ),
        ),
    ]
}

/// The two lines on stderr of a failure on the command line.
fn stderr_lines(out: &Output) -> (String, String) {
    let text = String::from_utf8_lossy(&out.stderr);
    let mut lines = text
        .lines()
        .filter(|line| !line.starts_with("duscope: warn"));
    let message = lines.next().unwrap_or_default().to_owned();
    let hint = lines.next().unwrap_or_default().to_owned();
    (message, hint)
}

/// A path nothing is at: a name not there, and paths past what a lookup by
/// path takes (1,024 bytes on macOS, 4,096 on Linux) whose directory lies
/// within the 4,096 a read a directory at a time descends, which that read
/// finds not there, as the walk does: a directory on the way gone, a file
/// where one would be, and a symbolic link on the way to a directory that
/// does not hold the rest, followed as a lookup by path follows it.
#[test]
fn p5_cli_07a_a_missing_path_is_scan_not_found_from_every_verb() {
    let env = TestEnv::new();
    let root = tree(&env);
    symlink("dir", root.join("dir-link")).unwrap();
    let long = |from: &str| (0..20).fold(root.join(from), |path, _| path.join("d".repeat(99)));
    let long_paths = [long("gone"), long("a.bin"), long("dir-link")];
    for long_path in &long_paths {
        assert!((1024..4096).contains(&long_path.as_os_str().len()));
    }
    // Past 4,096 bytes by its last name alone.
    let above = (0..(4096 - root.as_os_str().len()) / 100)
        .fold(root.clone(), |path, _| path.join("d".repeat(99)));
    let just_past = above.join("e".repeat(4150 - above.as_os_str().len() - 1));
    assert!(above.as_os_str().len() <= 4096 && just_past.as_os_str().len() == 4150);
    for missing in [vec![root.join("missing"), just_past], long_paths.to_vec()].concat() {
        for (verb, before) in ROUTES {
            let error = error(&route(&env, before, &missing), 3);
            assert_eq!(
                fields(&error),
                expect("scan_not_found", false, "agent"),
                "{before:?} {}: {error}",
                missing.display()
            );
            assert_eq!(
                error["message"],
                format!("{} does not exist", missing.display()),
                "{before:?}"
            );
            assert_eq!(
                error["hint"],
                format!("Check the path, or run duscope {verb} without one"),
                "{before:?}"
            );
        }
        for (verb, out) in file_routes(&env, &missing) {
            assert_eq!(out.status.code(), Some(3), "{verb}: {out:?}");
            assert_eq!(
                stderr_lines(&out),
                (
                    format!("duscope: {} does not exist", missing.display()),
                    format!("hint: Check the path, or run duscope {verb} without one")
                ),
                "{verb}"
            );
        }
    }
}

/// The hint of a path or a name longer than the system takes.
const LIMITS: &str = "Name a path of at most 4,096 bytes, each name at most 255 bytes";

/// A path spelled with `..`, which a read through descriptors does not
/// take, answered as the path it names, as the system resolves `..`, from
/// every verb: nothing there is `scan_not_found`, absolute or relative; a
/// directory on the way this user cannot search is `permission_denied`,
/// that directory left by `..` included, past what a lookup by path takes
/// on macOS (1,024 bytes) or not. explain resolves `..` in the path's
/// directory first and answers for the path that results, which it names
/// (here the same answer, since nothing is there, or the directory does not
/// resolve past the closed one); the walk verbs name the path as given.
#[test]
fn p5_cli_07a_a_path_with_dot_dot_answers_as_the_path_it_names() {
    let env = TestEnv::new();
    let root = tree(&env);
    let missing = root.join("dir").join("..").join("missing");
    let answers = |path: &Path, out: &Output, verb: &str, exit: i32| -> Value {
        let error = error(out, exit);
        let (code, message, hint) = if exit == 3 {
            (
                "scan_not_found",
                " does not exist",
                format!("Check the path, or run duscope {verb} without one"),
            )
        } else {
            (
                "permission_denied",
                "permission denied reading ",
                format!("Run duscope {verb} on a path you can read, or as a user who can read it"),
            )
        };
        let fixable_by = if exit == 3 { "agent" } else { "user" };
        assert_eq!(
            fields(&error),
            expect(code, false, fixable_by),
            "{verb} {}: {error}",
            path.display()
        );
        let said = error["message"].as_str().unwrap();
        assert!(
            said.ends_with(message) || said.starts_with(message),
            "{verb}: {said}"
        );
        assert_eq!(error["hint"], hint, "{verb}");
        error
    };
    let file_answers = |path: &Path, exit: i32| {
        for (verb, out) in file_routes(&env, path) {
            assert_eq!(out.status.code(), Some(exit), "{verb}: {out:?}");
            let (_, hint) = stderr_lines(&out);
            let hint_for = if exit == 3 {
                format!("hint: Check the path, or run duscope {verb} without one")
            } else {
                format!(
                    "hint: Run duscope {verb} on a path you can read, or as a user who can read it"
                )
            };
            assert_eq!(hint, hint_for, "{verb} {}", path.display());
        }
    };
    for (verb, before) in ROUTES {
        answers(&missing, &route(&env, before, &missing), verb, 3);
        // The same, relative to the working directory.
        let mut args = before.to_vec();
        args.extend(["../missing", "--json"]);
        let out = env
            .cmd()
            .current_dir(root.join("dir"))
            .args(&args)
            .output()
            .unwrap();
        answers(Path::new("../missing"), &out, verb, 3);
    }
    file_answers(&missing, 3);
    let Some(sweep) = Sweep::new(&env) else {
        return;
    };
    let swept = sweep.locked.parent().unwrap();
    // Through `..` to the closed directory, and out of it by `..`, which
    // the system looks up in the directory it leaves: one past 1,024
    // bytes, which a lookup by path on macOS does not take.
    let through = swept
        .join("..")
        .join(swept.file_name().unwrap())
        .join("locked")
        .join("f");
    let out_of = (0..20).fold(sweep.locked.join(".."), |path, _| path.join("d".repeat(99)));
    assert!((1024..4096).contains(&out_of.as_os_str().len()));
    for path in [&through, &out_of] {
        for (verb, before) in ROUTES {
            answers(path, &route(&env, before, path), verb, 4);
        }
        file_answers(path, 4);
    }
    drop(sweep);
}

/// A name longer than any entry's (past 255 bytes), and a path past the
/// 4,096 bytes both a lookup by path and a read a directory at a time take
/// (ENAMETOOLONG on both systems): `io_error` from every verb, as a root
/// whose name is too long has been from the first exit codes, and not
/// retryable, since every run meets the same refusal; the hint names the
/// limits.
#[test]
fn p5_cli_07a_a_path_too_long_is_one_io_error_from_every_verb() {
    let env = TestEnv::new();
    let root = tree(&env);
    let long_name = root.join("n".repeat(300));
    let long_path = (0..42).fold(root.clone(), |path, _| path.join("d".repeat(99)));
    assert!(long_path.as_os_str().len() > 4096);
    for long in [long_name, long_path] {
        let cannot_read = format!("cannot read {}: ", long.display());
        for (_, before) in ROUTES {
            let error = error(&route(&env, before, &long), 1);
            assert_eq!(
                fields(&error),
                expect("io_error", false, "user"),
                "{before:?} {}: {error}",
                long.display()
            );
            let message = error["message"].as_str().unwrap();
            assert!(message.starts_with(&cannot_read), "{before:?}: {message}");
            assert_eq!(error["hint"], LIMITS, "{before:?}");
        }
        for (verb, out) in file_routes(&env, &long) {
            assert_eq!(out.status.code(), Some(1), "{verb}: {out:?}");
            let (message, hint) = stderr_lines(&out);
            assert!(
                message.starts_with(&format!("duscope: {cannot_read}")),
                "{verb}: {message}"
            );
            assert_eq!(hint, format!("hint: {LIMITS}"), "{verb}");
        }
    }
}

/// A path under a directory this user may not search, past what a lookup
/// by path takes on macOS (1,024 bytes) or not, and a directory this user
/// may not list: `permission_denied` from every verb that reads it.
#[test]
fn p5_cli_07a_a_path_stat_denies_is_permission_denied_from_every_verb() {
    let env = TestEnv::new();
    let Some(sweep) = Sweep::new(&env) else {
        return;
    };
    // The entries under the closed directory, which no stat reaches, and
    // the closed directory itself, which no walk lists. explain and schema
    // read the directory's own entry, which a stat reaches: they answer for
    // it.
    let denied = sweep.denied();
    let long = (0..20).fold(sweep.locked.clone(), |path, _| path.join("d".repeat(99)));
    assert!((1024..4096).contains(&long.as_os_str().len()));
    let cases = [
        (&denied, ROUTES.len()),
        (&long, ROUTES.len()),
        (&sweep.locked, ROUTES.len() - 2),
    ];
    for (path, routes) in cases {
        for (verb, before) in &ROUTES[..routes] {
            let error = error(&route(&env, before, path), 4);
            assert_eq!(
                fields(&error),
                expect("permission_denied", false, "user"),
                "{before:?} {}: {error}",
                path.display()
            );
            assert_eq!(
                error["message"],
                format!("permission denied reading {}", path.display()),
                "{before:?}"
            );
            assert_eq!(
                error["hint"],
                format!("Run duscope {verb} on a path you can read, or as a user who can read it"),
                "{before:?}"
            );
        }
        for (verb, out) in file_routes(&env, path) {
            assert_eq!(out.status.code(), Some(4), "{verb}: {out:?}");
            assert_eq!(
                stderr_lines(&out),
                (
                    format!("duscope: permission denied reading {}", path.display()),
                    format!(
                        "hint: Run duscope {verb} on a path you can read, or as a user who can \
                         read it"
                    )
                ),
                "{verb}"
            );
        }
    }
    drop(sweep);
}

/// The answers of `duscope mcp --roots ROOT` to `calls`, each a tool and
/// its arguments, in order: each call's `structuredContent`.
fn tools(env: &TestEnv, root: &Path, calls: &[(&str, Value)]) -> Vec<Value> {
    served(env, &["mcp", "--roots", s(root)], calls)
}

/// The answers of the server `args` start to `calls`, as [`tools`].
fn served(env: &TestEnv, args: &[&str], calls: &[(&str, Value)]) -> Vec<Value> {
    let mut child = env
        .cmd()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for (id, (tool, arguments)) in calls.iter().enumerate() {
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
                "name": tool,
                "arguments": arguments,
            },
        });
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let answers: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (0..calls.len())
        .map(|id| {
            let answer = answers
                .iter()
                .find(|answer| answer["id"] == id)
                .unwrap_or_else(|| panic!("no answer to {id}: {answers:#?}"));
            answer["result"]["structuredContent"].clone()
        })
        .collect()
}

/// The tools that take a path, and the argument that names it.
/// `duscope_diff` names saved scans, not a path to read; `duscope_scans`
/// takes none.
const TOOLS: [(&str, &str); 9] = [
    ("duscope_scan", "root"),
    ("duscope_explain", "path"),
    ("duscope_top", "path"),
    ("duscope_by_type", "path"),
    ("duscope_stale", "path"),
    ("duscope_caches", "path"),
    ("duscope_summary", "path"),
    ("duscope_schema", "path"),
    ("duscope_query", "path"),
];

/// The calls of every tool in [`TOOLS`] for `path`.
fn calls_for(path: &Path) -> Vec<(&'static str, Value)> {
    TOOLS
        .iter()
        .map(|&(tool, argument)| {
            let mut arguments = json!({ argument: path });
            if tool == "duscope_query" {
                arguments["sql"] = json!("SELECT 1");
            }
            (tool, arguments)
        })
        .collect()
}

/// Through the tools: the two that stat or walk the path answer as the
/// command line does, each hint naming the tool; the others answer from a
/// saved scan alone, and say none holds the path (another failure, about
/// the saved scans, with the same code).
#[test]
fn p5_cli_07a_a_missing_or_denied_path_answers_through_the_tools_as_on_the_command_line() {
    let env = TestEnv::new();
    let root = tree(&env);
    let missing = root.join("missing");
    let answers = tools(&env, &root, &calls_for(&missing));
    for ((tool, _), answer) in TOOLS.iter().zip(&answers) {
        let error = &answer["error"];
        assert_eq!(
            fields(error),
            expect("scan_not_found", false, "agent"),
            "{tool}: {answer}"
        );
        let message = error["message"].as_str().unwrap();
        if matches!(*tool, "duscope_scan" | "duscope_explain") {
            assert_eq!(message, format!("{} does not exist", missing.display()));
            assert_eq!(
                error["hint"],
                format!("Check the path, or call {tool} without one"),
                "{tool}"
            );
        } else {
            assert!(message.starts_with("no saved scan"), "{tool}: {message}");
        }
    }
    // A file where a directory on the way was: on the command line nothing
    // is at the path; a tool call, which reads the path through descriptors
    // a directory at a time, says a file stands in a directory's place, and
    // the path itself must change.
    let file = root.join("a.bin");
    let under_file = file.join("x");
    for verb in ["scan", "explain"] {
        let error = error(&route(&env, &[verb], &under_file), 3);
        assert_eq!(
            fields(&error),
            expect("scan_not_found", false, "agent"),
            "{verb}: {error}"
        );
    }
    let answers = tools(&env, &root, &calls_for(&under_file));
    for ((tool, _), answer) in TOOLS.iter().zip(&answers) {
        let error = &answer["error"];
        if matches!(*tool, "duscope_scan" | "duscope_explain") {
            assert_eq!(
                fields(error),
                expect("path_changed", false, "agent"),
                "{tool}: {answer}"
            );
            assert_eq!(
                error["message"],
                format!(
                    "{} is no longer the path it was: a symbolic link or a file stands in the \
                     place of {}, a directory",
                    under_file.display(),
                    file.display()
                ),
                "{tool}"
            );
            assert_eq!(error["hint"], "Name the path again as it is now", "{tool}");
        } else {
            assert_eq!(
                fields(error),
                expect("scan_not_found", false, "agent"),
                "{tool}: {answer}"
            );
        }
    }
    let Some(sweep) = Sweep::new(&env) else {
        return;
    };
    let denied = sweep.denied();
    let parent = denied.parent().unwrap().parent().unwrap().to_owned();
    let answers = tools(&env, &parent, &calls_for(&denied));
    for ((tool, _), answer) in TOOLS.iter().zip(&answers) {
        let error = &answer["error"];
        if matches!(*tool, "duscope_scan" | "duscope_explain") {
            assert_eq!(
                fields(error),
                expect("permission_denied", false, "user"),
                "{tool}: {answer}"
            );
            assert_eq!(
                error["message"],
                format!("permission denied reading {}", denied.display()),
                "{tool}"
            );
            assert_eq!(
                error["hint"],
                format!(
                    "Call {tool} on a path you can read, or ask the person who runs the server to \
                     run it as a user who can read the path"
                ),
                "{tool}"
            );
        } else {
            assert_eq!(
                fields(error),
                expect("scan_not_found", false, "agent"),
                "{tool}: {answer}"
            );
        }
    }
    drop(sweep);
}

/// A handle names the entry the saved scan saw. Once its path holds
/// another (replaced), the same one changed, or a file where a directory on
/// the way was, the same handle meets the same change on every run, from a
/// shell and through `duscope_delete` alike: `path_changed`, not retryable,
/// and only a new handle, of what is there now, plans the path.
#[test]
fn p5_cli_07a_a_handle_whose_entry_changed_is_not_retryable() {
    let env = TestEnv::new();
    let root = tree(&env);
    fs::create_dir(root.join("held")).unwrap();
    fs::write(root.join("held/c.bin"), vec![5u8; 4000]).unwrap();
    let saved = run(&env, &["scan", s(&root), "--save", "--json"]);
    assert!(saved.status.success(), "{saved:?}");
    let handle = |path: &Path| {
        let out = run(&env, &["explain", s(path), "--json"]);
        assert!(out.status.success(), "{out:?}");
        let facts: Value = serde_json::from_slice(&out.stdout).unwrap();
        let handle = facts["result"]["handle"].as_str().unwrap().to_owned();
        (
            handle,
            facts["result"]["freeable_now_bytes"].as_u64().unwrap(),
        )
    };
    let (replaced, grown, moved) = (
        root.join("a.bin"),
        root.join("dir/b.bin"),
        root.join("held/c.bin"),
    );
    let handles = [handle(&replaced), handle(&grown), handle(&moved)];
    // Another file at the path; the same file, grown; a file where the
    // directory was.
    fs::remove_file(&replaced).unwrap();
    fs::write(&replaced, vec![7u8; 3000]).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&grown)
        .unwrap()
        .write_all(&[1u8; 9000])
        .unwrap();
    fs::remove_dir_all(root.join("held")).unwrap();
    fs::write(root.join("held"), b"a file now").unwrap();
    let mut calls = Vec::new();
    for (path, (handle, frees)) in [&replaced, &grown, &moved].iter().zip(&handles) {
        for (run_no, extra) in [(1, &[][..]), (2, &[][..]), (3, &["--yes"][..])] {
            let mut args = vec!["clean", "--from", handle, "--json"];
            args.extend(extra);
            let out = run(&env, &args);
            let error = error(&out, 1);
            assert_eq!(
                fields(&error),
                expect("path_changed", false, "agent"),
                "{} run {run_no}: {error}",
                path.display()
            );
            let hint = error["hint"].as_str().unwrap();
            assert!(hint.contains("duscope explain --json again"), "{hint}");
        }
        let item = json!({"path": path, "handle": handle, "expect_bytes": frees});
        // Twice each, as an agent that retried would call it.
        for _ in 0..2 {
            calls.push(("duscope_delete", json!({"items": [item], "dry_run": true})));
        }
    }
    let answers = served(
        &env,
        &["mcp", "--roots", s(&root), "--allow-delete"],
        &calls,
    );
    for ((_, call), answer) in calls.iter().zip(&answers) {
        let error = &answer["error"];
        assert_eq!(
            fields(error),
            expect("path_changed", false, "agent"),
            "{call}: {answer}"
        );
        let hint = error["hint"].as_str().unwrap();
        assert!(hint.contains("duscope_explain again"), "{hint}");
    }
    assert!(replaced.exists() && grown.exists());
}

/// A root a tool call finds a symbolic link at, one that leads nowhere or
/// round to itself: the call holds its root without following a link, so
/// every call reads the link again. `path_changed`, not retryable, however
/// often the agent calls.
#[test]
fn p5_cli_07a_a_link_a_tool_call_finds_as_its_root_is_not_retryable() {
    let env = TestEnv::new();
    let root = tree(&env);
    symlink("nowhere", root.join("dangling")).unwrap();
    symlink("loop2", root.join("loop1")).unwrap();
    symlink("loop1", root.join("loop2")).unwrap();
    let calls: Vec<(&str, Value)> = ["dangling", "dangling", "loop1", "loop1"]
        .iter()
        .map(|name| ("duscope_scan", json!({ "root": root.join(name) })))
        .collect();
    let answers = tools(&env, &root, &calls);
    for ((_, call), answer) in calls.iter().zip(&answers) {
        let error = &answer["error"];
        assert_eq!(
            fields(error),
            expect("path_changed", false, "agent"),
            "{call}: {answer}"
        );
    }
}

/// A root given from a shell as a symbolic link the scan cannot follow
/// answers as the path it leads to would: one that leads nowhere, or under
/// a file, is missing; one that leads under a directory this user cannot
/// search is denied; one that loops is a runtime error. Each hint names the
/// verb.
#[test]
fn p5_cli_07a_a_root_link_answers_as_the_path_it_leads_to() {
    let env = TestEnv::new();
    let root = tree(&env);
    let dangling = root.join("dangling");
    let under_file = root.join("under_file");
    let looped = root.join("loop1");
    symlink("nowhere", &dangling).unwrap();
    symlink("a.bin/x", &under_file).unwrap();
    symlink("loop2", &looped).unwrap();
    symlink("loop1", root.join("loop2")).unwrap();
    for verb in ["scan", "top", "summary"] {
        let nowhere = error(&route(&env, &[verb], &dangling), 3);
        assert_eq!(
            fields(&nowhere),
            expect("scan_not_found", false, "agent"),
            "{verb}: {nowhere}"
        );
        assert_eq!(
            nowhere["message"],
            format!("{} is a symbolic link to nothing", dangling.display()),
            "{verb}"
        );
        assert_eq!(
            nowhere["hint"],
            format!("Check the path, or run duscope {verb} without one"),
            "{verb}"
        );
        let under = error(&route(&env, &[verb], &under_file), 3);
        assert_eq!(
            fields(&under),
            expect("scan_not_found", false, "agent"),
            "{verb}: {under}"
        );
        assert_eq!(
            under["message"],
            format!("{} does not exist", under_file.display()),
            "{verb}"
        );
        // A loop in the root's place, or on the way to a path under it, of
        // any length a read takes, fails the same way on every run.
        let long = (0..20).fold(looped.clone(), |path, _| path.join("d".repeat(99)));
        assert!((1024..4096).contains(&long.as_os_str().len()));
        for path in [looped.clone(), looped.join("x"), long] {
            let looping = error(&route(&env, &[verb], &path), 1);
            assert_eq!(
                fields(&looping),
                expect("io_error", false, "user"),
                "{verb} {}: {looping}",
                path.display()
            );
            assert_eq!(
                looping["hint"],
                format!("Check the path, then run duscope {verb} again"),
                "{verb}"
            );
        }
    }
    let Some(sweep) = Sweep::new(&env) else {
        return;
    };
    let denied = root.join("denied");
    symlink(sweep.denied(), &denied).unwrap();
    for verb in ["scan", "top", "summary"] {
        let error = error(&route(&env, &[verb], &denied), 4);
        assert_eq!(
            fields(&error),
            expect("permission_denied", false, "user"),
            "{verb}: {error}"
        );
        assert_eq!(
            error["message"],
            format!("permission denied reading {}", denied.display()),
            "{verb}"
        );
        assert_eq!(
            error["hint"],
            format!("Run duscope {verb} on a path you can read, or as a user who can read it"),
            "{verb}"
        );
    }
    drop(sweep);
}

/// Twenty directories of 99-byte names under `root/chain`, the deepest
/// holding what `fill` made in it, its path past what a lookup by path
/// takes on macOS (1,024 bytes): `fill` runs on `root/chain` itself, and
/// each level is wrapped around the last by a rename, so that no call names
/// a path past 1,024 bytes. Returns the deepest directory.
fn deep(root: &Path, fill: impl FnOnce(&Path)) -> PathBuf {
    let chain = root.join("chain");
    let wrap = root.join("wrap");
    fs::create_dir_all(&chain).unwrap();
    fill(&chain);
    let name = "d".repeat(99);
    for _ in 0..20 {
        fs::create_dir(&wrap).unwrap();
        fs::rename(&chain, wrap.join(&name)).unwrap();
        fs::rename(&wrap, &chain).unwrap();
    }
    let deepest = (0..20).fold(chain, |path, _| path.join(&name));
    assert!((1024..4096).contains(&deepest.as_os_str().len()));
    deepest
}

/// `deep`'s links: one to nothing, one to a file under a directory this
/// user cannot search, a loop, and one to a directory beside it, which
/// holds a link to nothing and one under the closed directory too.
fn deep_links(root: &Path, closed: &Path) -> PathBuf {
    deep(root, |at| {
        fs::create_dir(at.join("dir")).unwrap();
        fs::write(at.join("dir/f"), b"f").unwrap();
        symlink("nowhere", at.join("dir/dangling")).unwrap();
        symlink(closed, at.join("dir/closed")).unwrap();
        symlink("nowhere", at.join("dangling")).unwrap();
        symlink(closed, at.join("closed")).unwrap();
        symlink("loop2", at.join("loop1")).unwrap();
        symlink("loop1", at.join("loop2")).unwrap();
        symlink("dir", at.join("to_dir")).unwrap();
    })
}

/// A path past what a lookup by path takes on macOS (1,024 bytes) that
/// ends at a symbolic link: `explain` and `schema`, which speak of the
/// link and do not follow it, never answer for where it leads (missing, or
/// under a closed directory). Where a lookup by path takes the path (on
/// Linux), they describe the link; where it does not (on macOS), the path
/// is there but too long to look up: `io_error`, not retryable.
#[test]
fn p5_cli_07a_a_long_path_ending_at_a_link_answers_for_the_link() {
    let env = TestEnv::new();
    let root = tree(&env);
    let Some(sweep) = Sweep::new(&env) else {
        return;
    };
    let deepest = deep_links(&root, &sweep.denied());
    for name in ["dangling", "closed"] {
        let link = deepest.join(name);
        let looked_up = fs::symlink_metadata(&link).is_ok();
        for verb in ["explain", "schema"] {
            let out = route(&env, &[verb], &link);
            if looked_up {
                assert_eq!(out.status.code(), Some(0), "{verb} {name}: {out:?}");
            } else {
                let error = error(&out, 1);
                assert_eq!(
                    fields(&error),
                    expect("io_error", false, "user"),
                    "{verb} {name}: {error}"
                );
            }
        }
    }
    drop(sweep);
}

/// A root past what a lookup by path takes on macOS (1,024 bytes) that is
/// a symbolic link answers as a short root link of the same kind, from
/// `scan`, `top` and `summary`: one to nothing is `scan_not_found`, one to
/// a file under a closed directory `permission_denied`, a loop `io_error`,
/// none of them retryable; so do the first two reached through a link on
/// the way. One to a directory is scanned where a lookup by
/// path takes the path (on Linux); where it does not (on macOS), the scan
/// does not follow it there: `path_changed`, not retryable, since every
/// run meets the same link.
#[test]
fn p5_cli_07a_a_long_root_link_answers_as_a_short_one() {
    let env = TestEnv::new();
    let root = tree(&env);
    let Some(sweep) = Sweep::new(&env) else {
        return;
    };
    let deepest = deep_links(&root, &sweep.denied());
    let to_dir = deepest.join("to_dir");
    let looked_up = fs::symlink_metadata(&to_dir).is_ok();
    for verb in ["scan", "top", "summary"] {
        let path = deepest.join("dangling");
        let nowhere = error(&route(&env, &[verb], &path), 3);
        assert_eq!(
            fields(&nowhere),
            expect("scan_not_found", false, "agent"),
            "{verb}: {nowhere}"
        );
        assert_eq!(
            nowhere["message"],
            format!("{} is a symbolic link to nothing", path.display()),
            "{verb}"
        );
        let path = deepest.join("closed");
        let denied = error(&route(&env, &[verb], &path), 4);
        assert_eq!(
            fields(&denied),
            expect("permission_denied", false, "user"),
            "{verb}: {denied}"
        );
        assert_eq!(
            denied["message"],
            format!("permission denied reading {}", path.display()),
            "{verb}"
        );
        let path = deepest.join("loop1");
        let looping = error(&route(&env, &[verb], &path), 1);
        assert_eq!(
            fields(&looping),
            expect("io_error", false, "user"),
            "{verb}: {looping}"
        );
        for (name, exit, code, fixable_by) in [
            ("dangling", 3, "scan_not_found", "agent"),
            ("closed", 4, "permission_denied", "user"),
        ] {
            let path = to_dir.join(name);
            let through = error(&route(&env, &[verb], &path), exit);
            assert_eq!(
                fields(&through),
                expect(code, false, fixable_by),
                "{verb} to_dir/{name}: {through}"
            );
        }
        let out = route(&env, &[verb], &to_dir);
        if looked_up {
            assert_eq!(out.status.code(), Some(0), "{verb}: {out:?}");
        } else {
            let changed = error(&out, 1);
            assert_eq!(
                fields(&changed),
                expect("path_changed", false, "agent"),
                "{verb}: {changed}"
            );
        }
    }
    drop(sweep);
}

/// `clean`'s items, named by path or by handle, and `duscope_delete`'s:
/// one not there is `scan_not_found`, one under a directory this user
/// cannot search `permission_denied`, as any path a command names, each
/// hint naming `clean` or the tool.
#[test]
fn p5_cli_07a_clean_answers_a_missing_or_denied_item_as_every_verb_does() {
    let env = TestEnv::new();
    let root = tree(&env);
    fs::create_dir(root.join("shut")).unwrap();
    fs::write(root.join("shut/c.bin"), vec![5u8; 4000]).unwrap();
    fs::write(root.join("gone.bin"), vec![3u8; 2000]).unwrap();
    let saved = run(&env, &["scan", s(&root), "--save", "--json"]);
    assert!(saved.status.success(), "{saved:?}");
    let item = |path: &Path| {
        let out = run(&env, &["explain", s(path), "--json"]);
        assert!(out.status.success(), "{out:?}");
        let facts: Value = serde_json::from_slice(&out.stdout).unwrap();
        let handle = facts["result"]["handle"].as_str().unwrap().to_owned();
        let frees = facts["result"]["freeable_now_bytes"].as_u64().unwrap();
        let item = json!({"path": path, "handle": handle, "expect_bytes": frees});
        (handle, item)
    };
    let gone = root.join("gone.bin");
    let (gone_handle, gone_item) = item(&gone);
    fs::remove_file(&gone).unwrap();
    for args in [
        vec!["clean", s(&gone), "--json"],
        vec!["clean", "--from", &gone_handle, "--json"],
    ] {
        let error = error(&run(&env, &args), 3);
        assert_eq!(
            fields(&error),
            expect("scan_not_found", false, "agent"),
            "{args:?}: {error}"
        );
        assert_eq!(
            error["message"],
            format!("{} does not exist", gone.display())
        );
        assert_eq!(
            error["hint"], "Check the path, then run duscope clean again",
            "{args:?}"
        );
    }
    let delete = |item: &Value| {
        let answers = served(
            &env,
            &["mcp", "--roots", s(&root), "--allow-delete"],
            &[("duscope_delete", json!({"items": [item], "dry_run": true}))],
        );
        answers[0]["error"].clone()
    };
    let gone_error = delete(&gone_item);
    assert_eq!(
        fields(&gone_error),
        expect("scan_not_found", false, "agent"),
        "{gone_error}"
    );
    assert_eq!(
        gone_error["hint"],
        "Check the path, then call duscope_delete again"
    );
    if !env.fixtures().unreadable_effective() {
        duscope_testkit::skip("running as root, the mode-000 directory is readable");
        return;
    }
    let shut = root.join("shut");
    let held = shut.join("c.bin");
    let (held_handle, held_item) = item(&held);
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
    for args in [
        vec!["clean", s(&held), "--json"],
        vec!["clean", "--from", &held_handle, "--json"],
    ] {
        let error = error(&run(&env, &args), 4);
        assert_eq!(
            fields(&error),
            expect("permission_denied", false, "user"),
            "{args:?}: {error}"
        );
        assert_eq!(
            error["message"],
            format!("permission denied reading {}", held.display())
        );
        assert_eq!(
            error["hint"], "Run duscope clean on a path you can read, or as a user who can read it",
            "{args:?}"
        );
    }
    let error = delete(&held_item);
    assert_eq!(
        fields(&error),
        expect("permission_denied", false, "user"),
        "{error}"
    );
    assert_eq!(
        error["hint"],
        "Call duscope_delete on a path you can read, or ask the person who runs the server to \
         run it as a user who can read the path"
    );
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(held.is_file());
}

/// A directory `duscope_delete`'s plan cannot hold open to measure, one
/// this user may search but not list: refused as the system refused it,
/// the hint naming the tool.
#[test]
fn p5_cli_07a_a_directory_a_delete_cannot_hold_open_names_the_tool() {
    let env = TestEnv::new();
    if !env.fixtures().unreadable_effective() {
        duscope_testkit::skip("running as root, a mode-0111 directory is listed");
        return;
    }
    let root = tree(&env);
    let dir = root.join("dir");
    let saved = run(&env, &["scan", s(&root), "--save", "--json"]);
    assert!(saved.status.success(), "{saved:?}");
    let out = run(&env, &["explain", s(&dir), "--json"]);
    assert!(out.status.success(), "{out:?}");
    let facts: Value = serde_json::from_slice(&out.stdout).unwrap();
    let item = json!({
        "path": dir,
        "handle": facts["result"]["handle"],
        "expect_bytes": facts["result"]["freeable_now_bytes"],
    });
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o111)).unwrap();
    let answers = served(
        &env,
        &["mcp", "--roots", s(&root), "--allow-delete"],
        &[("duscope_delete", json!({"items": [item], "dry_run": true}))],
    );
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let error = &answers[0]["error"];
    assert_eq!(
        fields(error),
        expect("permission_denied", false, "user"),
        "{}",
        answers[0]
    );
    assert_eq!(
        error["hint"],
        "Call duscope_delete on a directory you can read, or ask the person who runs the server \
         to run it as a user who can read the path"
    );
    assert!(dir.join("b.bin").is_file());
}

/// A `--roots` directory under one this user cannot search is refused as
/// any path is, `permission_denied`, exit 4; one not there is still the
/// command line's, `usage`.
#[test]
fn p5_cli_07a_a_root_the_server_cannot_reach_is_permission_denied() {
    let env = TestEnv::new();
    let root = tree(&env);
    let missing = root.join("missing");
    let out = run(&env, &["mcp", "--roots", s(&missing)]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let Some(sweep) = Sweep::new(&env) else {
        return;
    };
    let denied = sweep.denied();
    let out = run(&env, &["mcp", "--roots", s(&denied)]);
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    let (message, hint) = stderr_lines(&out);
    assert!(
        message.starts_with(&format!("duscope: --roots {}: ", denied.display())),
        "{message}"
    );
    assert_eq!(
        hint,
        "hint: Run duscope mcp with --roots naming directories you can read, or as a user who \
         can read them"
    );
    drop(sweep);
}

/// The files the command line or the configuration names, each with the
/// command that reads it: a flag's file of patterns or of rules, a file
/// the configuration's key names, the configuration itself, a saved scan
/// named by its file, and the file `import` reads. `dir` holds each file,
/// under the name the command gives; `config` is where each configuration
/// that names a file is written.
fn named_files(root: &Path, dir: &Path, config: &Path) -> Vec<(&'static str, Vec<String>)> {
    let file = |name: &str| dir.join(name).to_str().unwrap().to_owned();
    let configured = |name: &str, text: String| {
        let at = config.join(name);
        fs::write(&at, text).unwrap();
        at.to_str().unwrap().to_owned()
    };
    let root = s(root).to_owned();
    let classes = configured(
        "classes.config.toml",
        format!("[classes]\nextra = {:?}\n", file("classes.toml")),
    );
    let caches = configured(
        "caches.config.toml",
        format!("[caches]\nextra = {:?}\n", file("caches.toml")),
    );
    let args = |list: &[&str]| list.iter().map(|&a| a.to_owned()).collect::<Vec<_>>();
    vec![
        (
            "--exclude-from",
            args(&["top", &root, "--exclude-from", &file("opt.txt")]),
        ),
        (
            "--ignore-from",
            args(&["scan", &root, "--ignore-from", &file("opt.txt")]),
        ),
        (
            "--classes",
            args(&["by-type", &root, "--classes", &file("classes.toml")]),
        ),
        (
            "[classes] extra",
            args(&["by-type", &root, "--config", &classes]),
        ),
        (
            "[caches] extra",
            args(&["caches", &root, "--config", &caches]),
        ),
        (
            "--config",
            args(&["top", &root, "--config", &file("config.toml")]),
        ),
        (
            "--scan",
            args(&[
                "top",
                &root,
                "--trust",
                &file("scan.duscope"),
                "--scan",
                &file("scan.duscope"),
            ]),
        ),
        ("import", args(&["import", &file("import.json")])),
    ]
}

/// The command's answer under `--json`.
fn json_run(env: &TestEnv, args: &[String]) -> Output {
    env.cmd().args(args).arg("--json").output().unwrap()
}

#[test]
fn p5_cli_07a_a_missing_named_file_answers_its_kinds_code_from_every_flag() {
    let env = TestEnv::new();
    let root = tree(&env);
    let config = fs::canonicalize(env.tmp_dir()).unwrap();
    let none = config.join("none");
    for (named, args) in named_files(&root, &none, &config) {
        let out = json_run(&env, &args);
        let (exit, code, retryable, fixable_by) = match named {
            // A saved scan asked for: exit 3, as ever.
            "--scan" => (3, "scan_not_found", false, "agent"),
            // The file the verb reads, which no rerun finds either.
            "import" => (1, "io_error", false, "user"),
            // A file of options: the command line is wrong.
            _ => (2, "usage", false, "agent"),
        };
        let error = error(&out, exit);
        assert_eq!(
            fields(&error),
            expect(code, retryable, fixable_by),
            "{named}: {error}"
        );
        let hint = error["hint"].as_str().unwrap();
        match named {
            "--exclude-from" | "--ignore-from" | "--classes" => {
                assert!(
                    hint.starts_with(&format!("Check the file {named} names")),
                    "{hint}"
                );
            }
            "[classes] extra" | "[caches] extra" | "--config" => assert_eq!(
                hint,
                "Fix the configuration file, or run duscope with --config none"
            ),
            "import" => assert_eq!(hint, "Check the file's path"),
            _ => {}
        }
    }
    // A FIFO, a directory: refused for their kind, as a missing file is.
    let fifo = config.join("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    for file in [&fifo, &config] {
        let out = run(
            &env,
            &["top", s(&root), "--exclude-from", s(file), "--json"],
        );
        let error = error(&out, 2);
        assert_eq!(fields(&error), expect("usage", false, "agent"), "{error}");
    }
}

#[test]
fn p5_cli_07a_an_unreadable_named_file_answers_one_code() {
    let env = TestEnv::new();
    if !env.fixtures().unreadable_effective() {
        duscope_testkit::skip("running as root, a mode-000 file is readable");
        return;
    }
    let root = tree(&env);
    let config = fs::canonicalize(env.tmp_dir()).unwrap();
    let closed = config.join("closed");
    fs::create_dir(&closed).unwrap();
    let names = [
        "opt.txt",
        "classes.toml",
        "caches.toml",
        "config.toml",
        "scan.duscope",
        "import.json",
    ];
    for name in names {
        fs::write(closed.join(name), b"").unwrap();
        fs::set_permissions(closed.join(name), fs::Permissions::from_mode(0o000)).unwrap();
    }
    for (named, args) in named_files(&root, &closed, &config) {
        let out = json_run(&env, &args);
        let error = error(&out, 4);
        assert_eq!(
            fields(&error),
            expect("permission_denied", false, "user"),
            "{named}: {error}"
        );
        // The chmod that lets this user read the file it names.
        let hint = error["hint"].as_str().unwrap();
        assert!(hint.starts_with("Run chmod u+r "), "{named}: {hint}");
        assert!(
            names
                .iter()
                .any(|name| hint.contains(&format!("/closed/{name} "))),
            "{named}: {hint}"
        );
    }
    for name in names {
        fs::set_permissions(closed.join(name), fs::Permissions::from_mode(0o644)).unwrap();
    }
}

/// A file the command names that no read gets to, a loop of symbolic links
/// in its place or a name too long, is refused as a missing one is: `usage`,
/// exit 2, from every flag and from the configuration, and through
/// `duscope mcp --config` for the tables the configuration names alike;
/// `io_error`, not retryable, for `import`'s file; `scan_not_found` for a
/// saved scan's. A rerun meets it again.
#[test]
fn p5_cli_07a_a_link_loop_or_a_long_name_is_usage_from_every_flag() {
    let env = TestEnv::new();
    let root = tree(&env);
    let config = fs::canonicalize(env.tmp_dir()).unwrap();
    // Each file a link to itself; each file in a directory whose name is
    // past what the system takes.
    let loops = config.join("loops");
    fs::create_dir(&loops).unwrap();
    for name in [
        "opt.txt",
        "classes.toml",
        "caches.toml",
        "config.toml",
        "scan.duscope",
        "import.json",
    ] {
        symlink(name, loops.join(name)).unwrap();
    }
    let long = config.join("a".repeat(300));
    for (case, dir) in [("a loop of links", &loops), ("a name too long", &long)] {
        for (named, args) in named_files(&root, dir, &config) {
            match named {
                // A saved scan asked for by its file: none is there, exit 3
                // as for a missing one.
                "--scan" => {
                    let error = error(&json_run(&env, &args), 3);
                    assert_eq!(
                        fields(&error),
                        expect("scan_not_found", false, "agent"),
                        "{case}, {named}: {error}"
                    );
                    continue;
                }
                // The file the verb reads, which no rerun reads either.
                "import" => {
                    let error = error(&json_run(&env, &args), 1);
                    assert_eq!(
                        fields(&error),
                        expect("io_error", false, "user"),
                        "{case}, {named}: {error}"
                    );
                    assert_eq!(error["hint"], "Check the file's path", "{case}");
                    continue;
                }
                _ => {}
            }
            let error = error(&json_run(&env, &args), 2);
            assert_eq!(
                fields(&error),
                expect("usage", false, "agent"),
                "{case}, {named}: {error}"
            );
            let hint = error["hint"].as_str().unwrap();
            if named.starts_with("--") && named != "--config" {
                assert!(
                    hint.starts_with(&format!("Check the file {named} names")),
                    "{case}, {named}: {hint}"
                );
            } else {
                assert_eq!(
                    hint, "Fix the configuration file, or run duscope with --config none",
                    "{case}, {named}"
                );
            }
        }
        for (table, tool) in [("caches", "duscope_caches"), ("classes", "duscope_by_type")] {
            let configured = config.join(format!("{table}.mcp.toml"));
            let file = dir.join(format!("{table}.toml"));
            fs::write(&configured, format!("[{table}]\nextra = {:?}\n", s(&file))).unwrap();
            let args = ["mcp", "--roots", s(&root), "--config", s(&configured)];
            let answers = served(&env, &args, &[(tool, json!({ "path": root }))]);
            assert_eq!(
                fields(&answers[0]["error"]),
                expect("usage", false, "agent"),
                "{case}, {tool}: {}",
                answers[0]
            );
        }
    }
}

/// A file whose read fails for a reason of its own: where there is one,
/// `/proc/self/mem`, whose first page no process maps (EIO); else a
/// descriptor this process has not opened, through macOS's `/dev/fd`
/// (EBADF).
fn unreadable_for_its_own_reason() -> &'static str {
    if Path::new("/proc/self/mem").exists() {
        "/proc/self/mem"
    } else {
        "/dev/fd/250"
    }
}

/// A configuration file that cannot be read for a reason of its own says
/// to run the verb that read it again, whichever verb that is, `mcp`
/// included: the verb is named before the configuration is read.
#[test]
fn p5_cli_07a_a_configuration_read_failure_names_the_verb() {
    let env = TestEnv::new();
    let root = tree(&env);
    let file = unreadable_for_its_own_reason();
    for verb in ["top", "summary", "by-type"] {
        let out = run(&env, &[verb, s(&root), "--config", file, "--json"]);
        let error = error(&out, 1);
        assert_eq!(error["code"], "io_error", "{verb}: {error}");
        assert_eq!(
            error["hint"],
            format!("Run duscope {verb} again once the file can be read"),
            "{verb}"
        );
    }
    let out = run(&env, &["mcp", "--roots", s(&root), "--config", file]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        stderr_lines(&out).1,
        "hint: Run duscope mcp again once the file can be read"
    );
}

/// Modes taken from files and directories for a test, put back to 0755
/// when dropped, so that the environment's cleanup removes them.
#[derive(Default)]
struct Closed(Vec<PathBuf>);

impl Closed {
    fn set(&mut self, path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        self.0.push(path.to_owned());
    }
}

impl Drop for Closed {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
        }
    }
}

/// A file this user is denied, named by a flag, by the configuration, by a
/// key of it, by `--scan` or as `import`'s: where its own mode refuses the
/// read, the `chmod u+r` of the file; where a directory above it cannot be
/// searched (mode 000, or 0600, listed but not searched), that directory
/// and the `chmod u+x` of it. The configuration's default file, which no
/// flag names, may also be left unread with `--config none`.
#[test]
fn p5_cli_07a_a_denied_file_hint_names_what_to_open() {
    let env = TestEnv::new();
    if !env.fixtures().unreadable_effective() {
        duscope_testkit::skip("running as root, a mode-000 file is readable");
        return;
    }
    let root = tree(&env);
    let saved = run(&env, &["scan", s(&root), "--save", "--json"]);
    assert!(saved.status.success(), "{saved:?}");
    let scans = env.index_dir().join("scans");
    let index = fs::read_dir(&scans)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let dir = fs::canonicalize(env.tmp_dir()).unwrap();
    let mut closed = Closed::default();
    for (case, mode) in [("own", 0o755), ("shut", 0o000), ("listed", 0o600)] {
        let holder = dir.join(case);
        fs::create_dir(&holder).unwrap();
        for name in ["opt.txt", "config.toml", "caches.toml", "import.json"] {
            fs::write(holder.join(name), b"").unwrap();
        }
        fs::copy(&index, holder.join("scan.duscope")).unwrap();
        let caches = dir.join(format!("{case}.caches.config.toml"));
        let table = holder.join("caches.toml");
        fs::write(&caches, format!("[caches]\nextra = {:?}\n", s(&table))).unwrap();
        let file = |name: &str| s(&holder.join(name)).to_owned();
        let index = file("scan.duscope");
        let trusted = |verb: &[&str]| {
            let mut args: Vec<String> = verb.iter().map(|arg| (*arg).to_owned()).collect();
            args.extend(["--trust".to_owned(), index.clone()]);
            args
        };
        let routes: [(&str, Vec<String>); 8] = [
            (
                "--exclude-from",
                vec![
                    "top".into(),
                    s(&root).into(),
                    "--exclude-from".into(),
                    file("opt.txt"),
                ],
            ),
            (
                "--config",
                vec![
                    "top".into(),
                    s(&root).into(),
                    "--config".into(),
                    file("config.toml"),
                ],
            ),
            (
                "[caches] extra",
                vec![
                    "caches".into(),
                    s(&root).into(),
                    "--config".into(),
                    s(&caches).into(),
                ],
            ),
            (
                "--scan",
                vec![
                    "top".into(),
                    s(&root).into(),
                    "--trust".into(),
                    file("scan.duscope"),
                    "--scan".into(),
                    file("scan.duscope"),
                ],
            ),
            ("import", vec!["import".into(), file("import.json")]),
            ("scans --check", trusted(&["scans", "--check", &index])),
            ("diff", trusted(&["diff", &index, &index])),
            (
                "rescan --scan",
                trusted(&["rescan", s(&root), "--scan", &index]),
            ),
        ];
        if case == "own" {
            for name in [
                "opt.txt",
                "config.toml",
                "caches.toml",
                "import.json",
                "scan.duscope",
            ] {
                closed.set(&holder.join(name), 0o000);
            }
        } else {
            closed.set(&holder, mode);
        }
        for (named, args) in routes {
            let error = error(&json_run(&env, &args), 4);
            assert_eq!(
                fields(&error),
                expect("permission_denied", false, "user"),
                "{case}, {named}: {error}"
            );
            let hint = error["hint"].as_str().unwrap();
            if case == "own" {
                assert!(
                    hint.starts_with(&format!("Run chmod u+r {}/", holder.display()))
                        && hint.ends_with(
                            " where it is yours, or rerun duscope as a user who can read it"
                        ),
                    "{case}, {named}: {hint}"
                );
            } else {
                assert_eq!(
                    hint,
                    format!(
                        "The directory {0} above the file cannot be searched: run chmod u+x {0} \
                         where it is yours, or rerun duscope as a user who can read it",
                        holder.display()
                    ),
                    "{case}, {named}"
                );
            }
        }
    }
    // A symbolic link, in a directory this user may search, to a file under
    // one it may not, and a link to that link: the hint names the directory
    // the file lies under, not the link's own.
    for case in ["shut", "listed"] {
        let holder = dir.join(case);
        for (name, flag) in [("opt.txt", "--exclude-from"), ("config.toml", "--config")] {
            let link = dir.join(format!("{case}.{name}.link"));
            symlink(format!("{case}/{name}"), &link).unwrap();
            let chained = dir.join(format!("{case}.{name}.chained"));
            symlink(link.file_name().unwrap(), &chained).unwrap();
            for named in [&link, &chained] {
                let args = ["top", s(&root), flag, s(named)].map(str::to_owned);
                let error = error(&json_run(&env, &args), 4);
                assert_eq!(
                    error["hint"],
                    format!(
                        "The directory {0} above the file cannot be searched: run chmod u+x {0} \
                         where it is yours, or rerun duscope as a user who can read it",
                        holder.display()
                    ),
                    "{case}, {flag} {}: {error}",
                    named.display()
                );
            }
        }
    }
    // The default file, which --config none leaves unread.
    let home = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&home).unwrap();
    let config = home.join("config.toml");
    fs::write(&config, "").unwrap();
    closed.set(&config, 0o000);
    let default_file = error(&run(&env, &["top", s(&root), "--json"]), 4);
    assert_eq!(
        default_file["hint"],
        format!(
            "Run chmod u+r {} where it is yours, or run duscope with --config none",
            config.display()
        )
    );
    fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();
    closed.set(&home, 0o000);
    let default_dir = error(&run(&env, &["top", s(&root), "--json"]), 4);
    assert_eq!(
        default_dir["hint"],
        format!(
            "The directory {0} above the file cannot be searched: run chmod u+x {0} where it is \
             yours, or run duscope with --config none",
            home.display()
        )
    );
    drop(closed);
}

/// A `[caches] extra` table under a directory this user may not search:
/// `permission_denied` from a shell, wherever the configuration lies, and
/// through `duscope_caches` where the server's own configuration, outside
/// the roots, names it. A configuration within the roots, which a client
/// may have written, must name files that can be followed within them: one
/// that cannot be, for this reason or any other, is the configuration's
/// one error, `usage`, which gives no reason.
#[test]
fn p5_cli_07a_a_table_under_a_closed_directory_answers_by_where_the_configuration_lies() {
    let env = TestEnv::new();
    if !env.fixtures().unreadable_effective() {
        duscope_testkit::skip("running as root, a mode-000 directory is searchable");
        return;
    }
    let root = tree(&env);
    let dir = fs::canonicalize(env.tmp_dir()).unwrap();
    let mut closed = Closed::default();
    let cases = [
        ("the server's", dir.join("shut"), dir.join("server.toml")),
        ("a client's", root.join("shut"), root.join("client.toml")),
    ];
    for (_, holder, config) in &cases {
        fs::create_dir(holder).unwrap();
        let table = holder.join("caches.toml");
        fs::write(&table, "").unwrap();
        fs::write(config, format!("[caches]\nextra = {:?}\n", s(&table))).unwrap();
        closed.set(holder, 0o000);
    }
    for (whose, _, config) in &cases {
        let shell = error(
            &run(&env, &["caches", s(&root), "--config", s(config), "--json"]),
            4,
        );
        assert_eq!(
            fields(&shell),
            expect("permission_denied", false, "user"),
            "{whose}: {shell}"
        );
        let args = ["mcp", "--roots", s(&root), "--config", s(config)];
        let answers = served(&env, &args, &[("duscope_caches", json!({ "path": root }))]);
        let error = &answers[0]["error"];
        let (answer, message) = if *whose == "the server's" {
            (
                expect("permission_denied", false, "user"),
                "the file the configuration's [caches] extra names cannot be used",
            )
        } else {
            (
                expect("usage", false, "agent"),
                "duscope's configuration file cannot be used",
            )
        };
        assert_eq!(fields(error), answer, "{whose}: {error}");
        assert_eq!(error["message"], message, "{whose}");
    }
    drop(closed);
}

/// A socket named as a file, which no one reads as a file, is refused for
/// its kind as a FIFO or a directory is, whichever reader meets it and
/// whatever error its open gives: `usage` from every flag and from the
/// configuration, on the command line and through `duscope mcp --config`;
/// `io_error`, not retryable, as `import`'s file; `scan_not_found` as a
/// saved scan's.
#[test]
fn p5_cli_07a_a_socket_named_as_a_file_answers_for_its_kind() {
    let env = TestEnv::new();
    let root = tree(&env);
    let config = fs::canonicalize(env.tmp_dir()).unwrap();
    let sockets = config.join("sockets");
    fs::create_dir(&sockets).unwrap();
    // Each bound where its path fits in a socket address, then moved
    // beside the test's other files.
    for name in [
        "opt.txt",
        "classes.toml",
        "caches.toml",
        "config.toml",
        "scan.duscope",
        "import.json",
    ] {
        let short = std::env::temp_dir().join(format!("one-code-{}.sock", std::process::id()));
        drop(std::os::unix::net::UnixListener::bind(&short).unwrap());
        fs::rename(&short, sockets.join(name)).unwrap();
    }
    for (named, args) in named_files(&root, &sockets, &config) {
        let out = json_run(&env, &args);
        let (exit, code, fixable_by) = match named {
            "--scan" => (3, "scan_not_found", "agent"),
            "import" => (1, "io_error", "user"),
            _ => (2, "usage", "agent"),
        };
        let error = error(&out, exit);
        assert_eq!(
            fields(&error),
            expect(code, false, fixable_by),
            "{named}: {error}"
        );
    }
    for (table, tool) in [("caches", "duscope_caches"), ("classes", "duscope_by_type")] {
        let configured = config.join(format!("{table}.mcp.toml"));
        let file = sockets.join(format!("{table}.toml"));
        fs::write(&configured, format!("[{table}]\nextra = {:?}\n", s(&file))).unwrap();
        let args = ["mcp", "--roots", s(&root), "--config", s(&configured)];
        let answers = served(&env, &args, &[(tool, json!({ "path": root }))]);
        assert_eq!(
            fields(&answers[0]["error"]),
            expect("usage", false, "agent"),
            "{tool}: {}",
            answers[0]
        );
    }
}

/// The manual's EXIT STATUS lists under each status the error codes that
/// end a run with it, as the table every error object takes its exit from
/// (`duscope_core::envelope::ERROR_TABLE`) gives them.
#[test]
fn p5_cli_07a_the_manual_lists_each_exit_status_codes() {
    let env = TestEnv::new();
    let out = run(&env, &["man"]);
    assert!(out.status.success(), "{out:?}");
    let page = String::from_utf8(out.stdout).unwrap();
    let section = page
        .split(".SH \"EXIT STATUS\"")
        .nth(1)
        .and_then(|rest| rest.split("\n.SH ").next())
        .unwrap();
    let mut listed: Vec<(u8, Vec<String>)> = Vec::new();
    for paragraph in section.split(".TP\n.B ").skip(1) {
        let (status, text) = paragraph.split_once('\n').unwrap();
        let text = text.replace('\n', " ");
        let mut codes: Vec<String> = text
            .split_once("Codes: ")
            .map(|(_, rest)| rest.split('.').next().unwrap())
            .map(|list| list.split(", ").map(str::to_owned).collect())
            .unwrap_or_default();
        codes.sort();
        listed.push((status.trim().parse().unwrap(), codes));
    }
    let mut statuses: Vec<u8> = duscope_core::envelope::ERROR_TABLE
        .iter()
        .map(|row| row.exit)
        .chain([0])
        .collect();
    statuses.sort_unstable();
    statuses.dedup();
    let table: Vec<(u8, Vec<String>)> = statuses
        .iter()
        .map(|&status| {
            let mut codes: Vec<String> = duscope_core::envelope::ERROR_TABLE
                .iter()
                .filter(|row| row.exit == status)
                .map(|row| row.code.to_owned())
                .collect();
            codes.sort();
            (status, codes)
        })
        .collect();
    listed.sort();
    assert_eq!(listed, table, "the manual's EXIT STATUS");
}

#[test]
fn p5_cli_07a_a_missing_argument_is_named() {
    let env = TestEnv::new();
    for (args, named) in [
        (&["diff", "latest"][..], "<NEW>"),
        (&["query"][..], "--sql"),
        (&["mcp"][..], "--roots"),
    ] {
        let mut args = args.to_vec();
        args.push("--json");
        let error = error(&run(&env, &args), 2);
        assert_eq!(fields(&error), expect("usage", false, "agent"), "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.starts_with("the following required arguments were not provided: ")
                && message.contains(named),
            "{args:?}: {message}"
        );
        assert_eq!(
            error["hint"], "Run duscope --help for the verbs and their flags",
            "{args:?}"
        );
    }
}

#[test]
fn p5_cli_07a_a_bad_selector_names_the_argument_it_came_from() {
    let env = TestEnv::new();
    let root = tree(&env);
    let saved = run(&env, &["scan", s(&root), "--save", "--json"]);
    let saved: Value = serde_json::from_slice(&saved.stdout).unwrap();
    let id = saved["scan"]["id"].as_str().unwrap().to_owned();
    let file = s(&root.join("a.bin")).to_owned();
    let path = s(&root).to_owned();
    let why = "\"zz\" is not latest, a scan id or at least 4 of its leading hex digits, or a path \
               containing / or .";
    for (args, named) in [
        (vec!["top", &path, "--scan", "zz"], "--scan"),
        (vec!["schema", &path, "--scan", "zz"], "--scan"),
        (vec!["rescan", &path, "--scan", "zz"], "--scan"),
        (vec!["explain", &file, "--scan", "zz"], "--scan"),
        (vec!["explain", "--errors", "zz"], "--errors"),
        (vec!["scans", "--check", "zz"], "--check"),
        (vec!["diff", "zz", "latest"], "<OLD>"),
        (vec!["diff", &id, "zz"], "<NEW>"),
        (vec!["clean", &file, "--scan", "zz"], "--scan"),
    ] {
        let mut args = args.clone();
        args.push("--json");
        let error = error(&run(&env, &args), 2);
        assert_eq!(fields(&error), expect("usage", false, "agent"), "{error}");
        assert_eq!(error["message"], format!("{named} {why}"), "{args:?}");
    }
}

/// An id prefix two saved scans share, which no one scan answers, is a
/// usage error that names the argument it came from, as one that is no
/// selector is.
#[test]
fn p5_cli_07a_a_prefix_two_saved_scans_share_names_the_argument() {
    let env = TestEnv::new();
    let root = tree(&env);
    let saved = run(&env, &["scan", s(&root), "--save", "--json"]);
    let saved: Value = serde_json::from_slice(&saved.stdout).unwrap();
    let id = saved["scan"]["id"].as_str().unwrap().to_owned();
    let prefix = id[..4].to_owned();
    // A second saved scan whose id starts as the first one's does.
    let tail = if id[4..].starts_with('f') {
        "eeeeeeee"
    } else {
        "ffffffff"
    };
    let other = format!("{prefix}{tail}");
    let scans = env.index_dir().join("scans");
    fs::copy(
        scans.join(format!("{id}.db")),
        scans.join(format!("{other}.db")),
    )
    .unwrap();
    let file = s(&root.join("a.bin")).to_owned();
    let path = s(&root).to_owned();
    for (args, named) in [
        (vec!["top", &path, "--scan", &prefix], "--scan"),
        (vec!["schema", &path, "--scan", &prefix], "--scan"),
        (vec!["rescan", &path, "--scan", &prefix], "--scan"),
        (vec!["explain", &file, "--scan", &prefix], "--scan"),
        (vec!["clean", &file, "--scan", &prefix], "--scan"),
        (vec!["explain", "--errors", &prefix], "--errors"),
        (vec!["scans", "--check", &prefix], "--check"),
        (vec!["diff", &prefix, &id], "<OLD>"),
        (vec!["diff", &id, &prefix], "<NEW>"),
    ] {
        let mut args = args.clone();
        args.push("--json");
        let error = error(&run(&env, &args), 2);
        assert_eq!(fields(&error), expect("usage", false, "agent"), "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.starts_with(&format!(
                "{named} \"{prefix}\" starts the ids of 2 saved scans: "
            )),
            "{args:?}: {message}"
        );
    }
}

#[test]
fn p5_cli_07a_a_bad_configured_pattern_answers_as_the_flags_ask() {
    let env = TestEnv::new();
    let root = tree(&env);
    let dir = fs::canonicalize(env.tmp_dir()).unwrap();
    let hint = "hint: Fix the configuration file, or run duscope with --config none";
    // Each file asks for JSON; its errors answer as the flags ask, here
    // --plain: the message on stderr, nothing on stdout, and each message
    // names the file and the line of the value.
    let config = |name: &str, table: &str| {
        let file = dir.join(name);
        fs::write(&file, format!("[defaults]\nformat = \"json\"\n\n{table}")).unwrap();
        file
    };
    fs::write(dir.join("bad.toml"), "[[[bad\n").unwrap();
    let excludes = config(
        "excludes.toml",
        "[excludes]\npatterns = [\n  \"keep\",\n  \"[abc\",\n]\n",
    );
    let classes = config("classes.toml", "[classes]\nextra = \"bad.toml\"\n");
    let caches = config("caches.toml", "[caches]\nextra = \"bad.toml\"\n");
    let missing = config("missing.toml", "[caches]\nextra = \"absent.toml\"\n");
    for (verb, config, starts, line) in [
        (
            "top",
            &excludes,
            "duscope: the configuration's [excludes] \"[abc\": ",
            7,
        ),
        ("by-type", &classes, "duscope: [classes] extra ", 5),
        ("caches", &caches, "duscope: [caches] extra ", 5),
        ("explain", &caches, "duscope: [caches] extra ", 5),
        ("caches", &missing, "duscope: [caches] extra ", 5),
    ] {
        let out = run(&env, &[verb, s(&root), "--config", s(config), "--plain"]);
        assert_eq!(out.status.code(), Some(2), "{verb}: {out:?}");
        assert!(out.stdout.is_empty(), "{verb}: {out:?}");
        let (message, given) = stderr_lines(&out);
        assert!(message.starts_with(starts), "{verb}: {message}");
        assert!(
            message.ends_with(&format!(" ({}:{line})", config.display())),
            "{verb}: {message}"
        );
        assert_eq!(given, hint, "{verb}");
    }
    // A configured file this user cannot read: its own code and hint, and
    // still as the flags ask.
    if !env.fixtures().unreadable_effective() {
        duscope_testkit::skip("running as root, a mode-000 file is readable");
        return;
    }
    let closed = dir.join("closed.toml");
    fs::write(&closed, "").unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = config("unreadable.toml", "[caches]\nextra = \"closed.toml\"\n");
    let out = run(
        &env,
        &["caches", s(&root), "--config", s(&unreadable), "--plain"],
    );
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let (message, given) = stderr_lines(&out);
    assert!(
        message.starts_with("duscope: [caches] extra ")
            && message.ends_with(&format!(" ({}:5)", unreadable.display())),
        "{message}"
    );
    assert!(given.starts_with("hint: Run chmod u+r "), "{given}");
}

/// A rescan reads the `[caches] extra` table its saved scan names, which no
/// configuration in force names: one gone since is the saved scan's to
/// settle, with a hint about the saved scan, and is reported as the flags
/// and the configuration in force ask, JSON where it asks for JSON.
#[test]
fn p5_cli_07a_a_table_a_saved_scan_names_answers_as_the_saved_scans() {
    let env = TestEnv::new();
    let root = tree(&env);
    let dir = fs::canonicalize(env.tmp_dir()).unwrap();
    let table = dir.join("table.toml");
    fs::write(
        &table,
        "[[rule]]\nname = \"drop\"\nmarkers = [\"marker\"]\nregenerable_by = \"unknown\"\n",
    )
    .unwrap();
    let naming = dir.join("naming.toml");
    fs::write(&naming, format!("[caches]\nextra = {:?}\n", s(&table))).unwrap();
    let saved = run(
        &env,
        &[
            "scan",
            s(&root),
            "--save",
            "--exclude-caches",
            "--config",
            s(&naming),
            "--json",
        ],
    );
    assert!(saved.status.success(), "{saved:?}");
    fs::remove_file(&table).unwrap();
    let json = dir.join("json.toml");
    fs::write(&json, "[defaults]\nformat = \"json\"\n").unwrap();
    for config in [
        &["--config", "none", "--json"][..],
        &["--config", s(&json)][..],
    ] {
        let mut args = vec!["rescan", s(&root)];
        args.extend(config);
        let error = error(&run(&env, &args), 2);
        assert_eq!(
            fields(&error),
            expect("usage", false, "agent"),
            "{config:?}: {error}"
        );
        let message = error["message"].as_str().unwrap();
        assert!(
            message.starts_with(&format!(
                "the saved scan's [caches] extra {}: ",
                table.display()
            )),
            "{config:?}: {message}"
        );
        assert_eq!(
            error["hint"],
            "Put back the file the saved scan's [caches] extra names, or run duscope scan --save \
             to measure the tree with today's configuration",
            "{config:?}"
        );
    }
}
