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
